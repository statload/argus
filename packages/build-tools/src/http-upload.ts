/**
 * Uploads a JavaScript artifact set straight to the server (artifacts-v1: manifest → missing
 * blobs → finalize). No `argus` binary needed, so a web / Node / OTA build can upload from any CI
 * image that has Node. Mirrors `argus artifacts upload` for the kinds it supports.
 *
 * Native symbols (dSYM, ELF, R8 mapping) are uploaded here too, so a mobile build (Xcode phase,
 * Gradle task, EAS build) needs nothing but Node. The server parses every native file itself and
 * indexes the debug ids it finds inside (artifacts-v1 §3); the Mach-O UUIDs read here are declared
 * in the manifest, which the server verifies, and printed so the build log names them.
 */
import { createHash } from 'node:crypto';
import { createReadStream, openSync, readSync, closeSync, statSync, readFileSync } from 'node:fs';
import { Readable } from 'node:stream';
import { basename, dirname, relative, sep } from 'node:path';
import { manifestName, type UploadPlan } from './collect';
import { elfInfo, machoUuids } from './native-ids';

export type HttpBody = string | Uint8Array | { stream: () => ReadableStream<Uint8Array>; size: number };

export type HttpFetch = (url: string, init: { method: string; headers: Record<string, string>; body?: HttpBody }) => Promise<{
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
  kind: 'sourcemap' | 'hermes_sourcemap' | 'js_bundle' | 'dsym' | 'elf' | 'proguard';
  name: string;
  bundle_name?: string;
  sha256: string;
  size: number;
  debug_ids?: { debug_id: string; arch?: string }[];
}

interface Found {
  path: string;
  file: ManifestFileEntry;
}

const NATIVE_KINDS = new Set(['dsym', 'elf', 'proguard']);

/** True when every file of the plan is JavaScript (source maps and bundles). */
export function isJsOnlyPlan(plan: UploadPlan): boolean {
  return plan.files.length > 0 && plan.files.every((f) => !NATIVE_KINDS.has(f.kind));
}

/**
 * Name of a native file inside its set: short and stable, without the build machine's paths.
 * dSYM → from the `.dSYM` directory on; ELF → `<abi>/<lib>.so`; mapping → `mapping.txt`.
 */
function nativeName(path: string, kind: string): string {
  const parts = path.split(sep);
  if (kind === 'dsym') {
    const i = parts.findIndex((p) => p.endsWith('.dSYM'));
    if (i >= 0) return parts.slice(i).join('/');
  }
  if (kind === 'elf') return `${basename(dirname(path))}/${basename(path)}`;
  return basename(path);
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
  const native = !isJsOnlyPlan(plan);
  for (const path of paths) {
    const kind = plan.files.find((f) => f.path === path)!.kind;
    const size = statSync(path).size;
    if (size === 0) throw new Error(`Argus: ${path} is empty`);
    const sha256 = await sha256File(path);
    if (kind === 'dsym') {
      const ids = machoUuids(path);
      if (ids.length === 0) throw new Error(`Argus: ${path} is not a Mach-O file with an LC_UUID (not a dSYM DWARF file?)`);
      found.push({ path, file: { kind, name: nativeName(path, kind), sha256, size, debug_ids: ids.map((i) => ({ debug_id: i.debugId, arch: i.arch })) } });
    } else if (kind === 'elf') {
      const info = elfInfo(path);
      if (!info) throw new Error(`Argus: ${path} is not an ELF file`);
      if (!info.buildId) throw new Error(`Argus: ${path} has no GNU build id; tombstones name libraries by build id, so it could never be matched (link with -Wl,--build-id)`);
      // Not declared: the server decides whether the object is usable and indexes the id itself.
      found.push({ path, file: { kind, name: nativeName(path, kind), sha256, size } });
    } else if (kind === 'proguard') {
      found.push({ path, file: { kind, name: nativeName(path, kind), sha256, size } });
    } else if (kind === 'sourcemap') {
      const name = native && plan.stripPrefix === undefined ? basename(path) : setName(plan, path);
      found.push({
        path,
        file: { kind: isHermesMap(path) ? 'hermes_sourcemap' : 'sourcemap', name, bundle_name: manifestName(plan, path), sha256, size },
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
  const { body, ...rest } = init;
  const request: RequestInit & { duplex?: 'half' } = { ...rest };
  if (body !== undefined) {
    if (typeof body === 'object' && 'stream' in body) {
      request.body = body.stream() as unknown as NonNullable<RequestInit['body']>;
      request.duplex = 'half';
      request.headers = { ...rest.headers, 'content-length': String(body.size) };
    } else request.body = body as NonNullable<RequestInit['body']>;
  }
  const res = await fetch(url, request as RequestInit);
  return { status: res.status, text: () => res.text() };
};

/** Files above this are streamed from disk instead of read into memory (dSYMs reach hundreds of MB). */
const STREAM_ABOVE = 32 * 1024 * 1024;

function fileBody(path: string, size: number): HttpBody {
  if (size <= STREAM_ABOVE) return readFileSync(path);
  return { size, stream: () => Readable.toWeb(createReadStream(path)) as unknown as ReadableStream<Uint8Array> };
}

async function call(doFetch: HttpFetch, method: string, url: string, key: string, body?: { json?: unknown; bytes?: HttpBody }): Promise<Record<string, unknown>> {
  const headers: Record<string, string> = { authorization: `Bearer ${key}` };
  let payload: HttpBody | undefined;
  if (body?.json !== undefined) {
    headers['content-type'] = 'application/json';
    payload = JSON.stringify(body.json);
  } else if (body?.bytes) {
    headers['content-type'] = 'application/octet-stream';
    payload = body.bytes;
  }
  const init: { method: string; headers: Record<string, string>; body?: HttpBody } = { method, headers };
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
export interface UploadedFile {
  name: string;
  kind: string;
  /** Debug ids the SERVER found inside the file (dSYM UUID / ELF build id), lower-case hex. */
  debugIds: { debugId: string; arch?: string }[];
}

export interface HttpUploadResult {
  status: string;
  uploaded: number;
  files: number;
  /** Per-file view after finalize (empty for a dry run). */
  setFiles: UploadedFile[];
  reprocessQueued: number;
  /** Files the project already stored (same bytes, verified as the same kind): not sent again. */
  alreadyStored: number;
  /** Builds the project's artifact storage quota evicted to make room for this upload. */
  evicted: EvictedBuild[];
}

/** A build the server evicted under the project's artifact storage quota (docs/adr/0034 §3). */
export interface EvictedBuild {
  artifactSetId: string;
  release?: string;
  createdAt?: string;
  freedBytes: number;
}

function evictedOf(answer: Record<string, unknown>): EvictedBuild[] {
  if (!Array.isArray(answer.evicted)) return [];
  return (answer.evicted as Record<string, unknown>[]).map((e) => ({
    artifactSetId: String(e.artifact_set_id ?? ''),
    ...(typeof e.release === 'string' ? { release: e.release } : {}),
    ...(typeof e.created_at === 'string' ? { createdAt: e.created_at } : {}),
    freedBytes: typeof e.freed_bytes === 'number' ? e.freed_bytes : 0,
  }));
}

export async function uploadPlanOverHttp(plan: UploadPlan, options: HttpUploadOptions): Promise<HttpUploadResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const { manifest, found } = await buildManifest(plan);
  if (options.dryRun) {
    log(JSON.stringify(manifest, null, 2));
    return { status: 'dry_run', uploaded: 0, files: found.length, setFiles: [], reprocessQueued: 0, alreadyStored: 0, evicted: [] };
  }
  const base = options.url.replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(base)) throw new Error('Argus: ARGUS_URL must be the server base URL (https://host)');
  const doFetch = options.fetch ?? defaultFetch;
  const id = encodeURIComponent(plan.artifactSetId);

  let created: Record<string, unknown>;
  try {
    created = await call(doFetch, 'POST', `${base}/v1/artifact-sets`, options.uploadKey, { json: manifest });
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (msg.includes('HTTP 409') && msg.includes('manifest_conflict')) {
      throw new Error(
        `Argus: artifact set ${plan.artifactSetId} already exists with different files. An artifact set id belongs to exactly one build: ` +
          'do not reuse ARGUS_ARTIFACT_SET_ID* across builds (unset it and the build step generates one per build).',
      );
    }
    throw e;
  }
  const states = Array.isArray(created.files) ? (created.files as { sha256?: string; state?: string }[]) : [];
  const done = new Set<string>();
  let uploaded = 0;
  const alreadyStored = states.filter((f) => f.state === 'uploaded').length;
  if (alreadyStored > 0) log(`[argus] ${alreadyStored} file(s) already stored by the project (same bytes): not sent again`);
  const evicted: EvictedBuild[] = [];
  let storage: Record<string, unknown> | undefined;
  for (const f of states) {
    if (!f.sha256 || f.state === 'uploaded' || done.has(f.sha256)) continue;
    done.add(f.sha256);
    const local = found.find((x) => x.file.sha256 === f.sha256);
    if (!local) throw new Error(`Argus: server asks for unknown blob ${f.sha256}`);
    log(`[argus] uploading ${local.file.name} (${local.file.size} bytes)`);
    const answer = await call(doFetch, 'PUT', `${base}/v1/artifact-sets/${id}/files/${f.sha256}`, options.uploadKey, { bytes: fileBody(local.path, local.file.size) });
    for (const e of evictedOf(answer)) {
      evicted.push(e);
      log(`[argus] storage quota: evicted build ${e.artifactSetId}${e.release ? ` (release ${e.release})` : ''}, ${(e.freedBytes / 1e6).toFixed(1)} MB freed, to make room; its events show "artifact missing" (evicted by quota) until it is uploaded again`);
    }
    if (answer.storage && typeof answer.storage === 'object') storage = answer.storage as Record<string, unknown>;
    uploaded++;
  }
  const final = await call(doFetch, 'POST', `${base}/v1/artifact-sets/${id}/finalize`, options.uploadKey);
  const status = typeof final.status === 'string' ? final.status : 'unknown';
  const queued = typeof final.reprocess_queued === 'number' ? final.reprocess_queued : 0;
  const used = storage && typeof storage.used_bytes === 'number' && typeof storage.quota_bytes === 'number' ? `; project artifact storage ${(storage.used_bytes / 1e6).toFixed(1)} of ${(storage.quota_bytes / 1e6).toFixed(0)} MB` : '';
  log(`[argus] set ${plan.artifactSetId}: ${status}, ${found.length} file(s), ${uploaded} uploaded${queued > 0 ? `, ${queued} waiting event(s) queued for reprocessing` : ''}${used}`);
  const setFiles: UploadedFile[] = (Array.isArray(final.files) ? (final.files as Record<string, unknown>[]) : []).map((f) => ({
    name: String(f.name ?? ''),
    kind: String(f.kind ?? ''),
    debugIds: (Array.isArray(f.debug_ids) ? (f.debug_ids as { debug_id?: string; arch?: string | null }[]) : []).map((d) => ({
      debugId: String(d.debug_id ?? ''),
      ...(d.arch ? { arch: d.arch } : {}),
    })),
  }));
  for (const f of setFiles) for (const d of f.debugIds) log(`[argus]   ${f.kind} ${f.name}: debug id ${d.debugId}${d.arch ? ` (${d.arch})` : ''}`);
  if (status !== 'ready') throw new Error(`Argus: artifact set ${plan.artifactSetId} is not ready (${status})`);
  return { status, uploaded, files: found.length, setFiles, reprocessQueued: queued, alreadyStored, evicted };
}
