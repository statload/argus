/**
 * Uploads a JavaScript artifact set straight to the server (artifacts-v1: manifest → missing
 * blobs → finalize). No `argus` binary needed, so a web / Node / OTA build can upload from any CI
 * image that has Node. Mirrors `argus artifacts upload` for the kinds it supports.
 *
 * Native symbols (dSYM, ELF, R8 mapping) are NOT uploaded here: the CLI validates them locally
 * with the server's own parser and declares their debug ids. Plans that contain them go through
 * the CLI.
 */
import { createHash } from 'node:crypto';
import { createReadStream, openSync, readSync, closeSync, statSync, readFileSync } from 'node:fs';
import { basename, relative, sep } from 'node:path';
import { manifestName, type UploadPlan } from './collect';

export type HttpFetch = (url: string, init: { method: string; headers: Record<string, string>; body?: string | Uint8Array }) => Promise<{
  status: number;
  text(): Promise<string>;
}>;

export interface HttpUploadOptions {
  /** Server base URL, e.g. `https://argus.example.com`. */
  url: string;
  /** Upload key (kind `upload`). */
  uploadKey: string;
  dryRun?: boolean;
  fetch?: HttpFetch;
  log?: (line: string) => void;
}

export interface ManifestFileEntry {
  kind: 'sourcemap' | 'hermes_sourcemap' | 'js_bundle';
  name: string;
  bundle_name?: string;
  sha256: string;
  size: number;
}

interface Found {
  path: string;
  file: ManifestFileEntry;
}

const NATIVE_KINDS = new Set(['dsym', 'elf', 'proguard']);

/** True when every file of the plan can be uploaded without the CLI. */
export function isJsOnlyPlan(plan: UploadPlan): boolean {
  return plan.files.length > 0 && plan.files.every((f) => !NATIVE_KINDS.has(f.kind));
}

function sha256File(path: string): Promise<string> {
  return new Promise((resolvePromise, reject) => {
    const hash = createHash('sha256');
    createReadStream(path)
      .on('data', (chunk) => hash.update(chunk))
      .on('error', reject)
      .on('end', () => resolvePromise(hash.digest('hex')));
  });
}

/** Hermes-composed maps carry Metro's function map; that is what makes them "hermes" maps. */
function isHermesMap(path: string): boolean {
  const needle = 'x_facebook_sources';
  const head = Buffer.alloc(256 * 1024);
  const fd = openSync(path, 'r');
  let n = 0;
  try {
    n = readSync(fd, head, 0, head.length, 0);
  } finally {
    closeSync(fd);
  }
  if (head.subarray(0, n).includes(needle)) return true;
  return statSync(path).size > n && readFileSync(path).includes(needle);
}

/** The name of a file inside the set: its path below the strip prefix (the CLI's rule). */
function setName(plan: Pick<UploadPlan, 'stripPrefix'>, file: string): string {
  const prefix = plan.stripPrefix;
  const inside = prefix && (file === prefix || file.startsWith(prefix.endsWith(sep) ? prefix : prefix + sep));
  return (inside ? relative(prefix, file) : file).split(sep).join('/').replace(/^\/+/, '');
}

/** Builds the manifest for a JS-only plan. Exported for tests and `--dry-run`. */
export async function buildManifest(plan: UploadPlan): Promise<{ manifest: Record<string, unknown>; found: Found[] }> {
  const found: Found[] = [];
  const paths = [...new Set(plan.files.map((f) => f.path))].sort();
  for (const path of paths) {
    const kind = plan.files.find((f) => f.path === path)!.kind;
    if (NATIVE_KINDS.has(kind)) throw new Error(`Argus: ${basename(path)} is a native symbol file; upload it with the argus CLI`);
    const size = statSync(path).size;
    if (size === 0) throw new Error(`Argus: ${path} is empty`);
    const sha256 = await sha256File(path);
    if (kind === 'sourcemap') {
      found.push({
        path,
        file: { kind: isHermesMap(path) ? 'hermes_sourcemap' : 'sourcemap', name: setName(plan, path), bundle_name: manifestName(plan, path), sha256, size },
      });
    } else {
      found.push({ path, file: { kind: 'js_bundle', name: manifestName(plan, path), sha256, size } });
    }
  }
  // The same file reached through two paths must not appear twice under one name.
  found.sort((a, b) => (a.file.name < b.file.name ? -1 : a.file.name > b.file.name ? 1 : 0));
  const unique = found.filter((f, i) => i === 0 || found[i - 1]!.file.name !== f.file.name);
  if (unique.length === 0) throw new Error('Argus: no artifacts found in the given paths');

  const manifest: Record<string, unknown> = {
    schema_version: 1,
    artifact_set_id: plan.artifactSetId,
    platform: plan.platform,
    is_embedded: !plan.ota,
    files: unique.map((f) => f.file),
  };
  const set = (key: string, value: string | undefined): void => {
    if (value !== undefined && value !== '') manifest[key] = value;
  };
  set('release', plan.release);
  set('dist', plan.dist);
  set('native_release', plan.nativeRelease);
  set('native_build', plan.nativeBuild);
  set('runtime_version', plan.runtimeVersion);
  set('update_id', plan.updateId);
  set('git_sha', plan.gitSha);
  set('parent_artifact_set_id', plan.parentSetId);
  return { manifest, found: unique };
}

const defaultFetch: HttpFetch = async (url, init) => {
  const res = await fetch(url, init as RequestInit);
  return { status: res.status, text: () => res.text() };
};

async function call(doFetch: HttpFetch, method: string, url: string, key: string, body?: { json?: unknown; bytes?: Uint8Array }): Promise<Record<string, unknown>> {
  const headers: Record<string, string> = { authorization: `Bearer ${key}` };
  let payload: string | Uint8Array | undefined;
  if (body?.json !== undefined) {
    headers['content-type'] = 'application/json';
    payload = JSON.stringify(body.json);
  } else if (body?.bytes) {
    headers['content-type'] = 'application/octet-stream';
    payload = body.bytes;
  }
  const init: { method: string; headers: Record<string, string>; body?: string | Uint8Array } = { method, headers };
  if (payload !== undefined) init.body = payload;
  let res;
  try {
    res = await doFetch(url, init);
  } catch (e) {
    throw new Error(`Argus: cannot reach ${new URL(url).origin} (${e instanceof Error ? e.message : String(e)})`);
  }
  const text = await res.text();
  let parsed: unknown;
  try {
    parsed = text ? JSON.parse(text) : {};
  } catch {
    parsed = undefined;
  }
  if (res.status < 200 || res.status >= 300) {
    const detail = parsed && typeof parsed === 'object' ? JSON.stringify(parsed) : text.slice(0, 300);
    throw new Error(`Argus: ${method} ${new URL(url).pathname} → HTTP ${res.status} ${detail}`);
  }
  if (!parsed || typeof parsed !== 'object') throw new Error(`Argus: ${method} ${new URL(url).pathname} did not return JSON (is ARGUS_URL the server's base URL?)`);
  return parsed as Record<string, unknown>;
}

/**
 * Creates the set, uploads the blobs the server does not have yet and finalizes. Idempotent:
 * re-running with identical files uploads nothing. Throws unless the set ends up `ready`.
 */
export async function uploadPlanOverHttp(plan: UploadPlan, options: HttpUploadOptions): Promise<{ status: string; uploaded: number; files: number }> {
  const log = options.log ?? ((line: string) => console.error(line));
  const { manifest, found } = await buildManifest(plan);
  if (options.dryRun) {
    log(JSON.stringify(manifest, null, 2));
    return { status: 'dry_run', uploaded: 0, files: found.length };
  }
  const base = options.url.replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(base)) throw new Error('Argus: ARGUS_URL must be the server base URL (https://host)');
  const doFetch = options.fetch ?? defaultFetch;
  const id = encodeURIComponent(plan.artifactSetId);

  const created = await call(doFetch, 'POST', `${base}/v1/artifact-sets`, options.uploadKey, { json: manifest });
  const states = Array.isArray(created.files) ? (created.files as { sha256?: string; state?: string }[]) : [];
  const done = new Set<string>();
  let uploaded = 0;
  for (const f of states) {
    if (!f.sha256 || f.state === 'uploaded' || done.has(f.sha256)) continue;
    done.add(f.sha256);
    const local = found.find((x) => x.file.sha256 === f.sha256);
    if (!local) throw new Error(`Argus: server asks for unknown blob ${f.sha256}`);
    log(`[argus] uploading ${local.file.name} (${local.file.size} bytes)`);
    await call(doFetch, 'PUT', `${base}/v1/artifact-sets/${id}/files/${f.sha256}`, options.uploadKey, { bytes: readFileSync(local.path) });
    uploaded++;
  }
  const final = await call(doFetch, 'POST', `${base}/v1/artifact-sets/${id}/finalize`, options.uploadKey);
  const status = typeof final.status === 'string' ? final.status : 'unknown';
  const queued = typeof final.reprocess_queued === 'number' ? final.reprocess_queued : 0;
  log(`[argus] set ${plan.artifactSetId}: ${status}, ${found.length} file(s), ${uploaded} uploaded${queued > 0 ? `, ${queued} waiting event(s) queued for reprocessing` : ''}`);
  if (status !== 'ready') throw new Error(`Argus: artifact set ${plan.artifactSetId} is not ready (${status})`);
  return { status, uploaded, files: found.length };
}
