/**
 * Runs upload plans: JavaScript sets go straight to the server over HTTP (no binary needed),
 * sets with native symbols through the Rust CLI (`argus artifacts upload`).
 */
import { spawn } from 'node:child_process';
import { formatCommand, uploadArgs, type UploadPlan } from './collect';
import { uploadPlanOverHttp, type HttpFetch, type HttpUploadResult } from './http-upload';

export interface RunResult {
  plan: UploadPlan;
  command: string;
  code: number;
  /** HTTP transport: what the server reported after finalize. */
  http?: HttpUploadResult;
  /** Why the upload failed, when it did. */
  error?: string;
}

export interface RunOptions {
  /** The `argus` binary. Default: `$ARGUS_BIN`, else `argus` on PATH. */
  bin?: string;
  /** Pass `--dry-run`: the CLI prints the manifest and uploads nothing. */
  dryRun?: boolean;
  /** Server base URL (`--url`). Default: the CLI's own `ARGUS_URL` handling. */
  url?: string;
  env?: Record<string, string | undefined>;
  cwd?: string;
  /**
   * `http`: upload from Node (JS and native artifacts). `cli`: run the `argus` binary. Default
   * `auto` (env `ARGUS_UPLOAD_TRANSPORT`): HTTP unless `ARGUS_BIN` names a binary.
   */
  transport?: 'auto' | 'http' | 'cli';
  /** HTTP client for the `http` transport, replaceable in tests. */
  fetch?: HttpFetch;
  /** Process launcher, replaceable in tests. Resolves with the exit code. */
  exec?: (bin: string, args: string[], opts: { env: Record<string, string | undefined>; cwd: string }) => Promise<number>;
  log?: (line: string) => void;
}

function defaultExec(bin: string, args: string[], opts: { env: Record<string, string | undefined>; cwd: string }): Promise<number> {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(bin, args, { stdio: 'inherit', env: opts.env as NodeJS.ProcessEnv, cwd: opts.cwd });
    child.on('error', (e: NodeJS.ErrnoException) => {
      reject(e.code === 'ENOENT' ? new Error(`Argus: cannot run "${bin}" — install the argus CLI or set ARGUS_BIN`) : e);
    });
    child.on('close', (code) => resolvePromise(code ?? 1));
  });
}

/**
 * Uploads the plans one after another and stops at the first failure (a build must not be
 * promoted with a half-uploaded artifact set). Credentials come from the environment
 * (`ARGUS_UPLOAD_KEY`); they are never placed on the command line.
 */
export async function runUploads(plans: UploadPlan[], options: RunOptions = {}): Promise<RunResult[]> {
  const env = options.env ?? process.env;
  const cwd = options.cwd ?? process.cwd();
  const bin = options.bin ?? env.ARGUS_BIN ?? 'argus';
  const exec = options.exec ?? defaultExec;
  const log = options.log ?? ((line: string) => console.error(line));
  const requested = options.transport ?? env.ARGUS_UPLOAD_TRANSPORT ?? 'auto';
  if (requested !== 'auto' && requested !== 'http' && requested !== 'cli') throw new Error(`Argus: unknown upload transport "${requested}" (auto, http or cli)`);
  const transport: 'auto' | 'http' | 'cli' = requested;
  const results: RunResult[] = [];
  if (!options.dryRun && !env.ARGUS_UPLOAD_KEY) throw new Error('Argus: ARGUS_UPLOAD_KEY is not set (an upload key, never the public ingest key)');
  for (const plan of plans) {
    const argOpts: { dryRun?: boolean; url?: string } = {};
    if (options.dryRun) argOpts.dryRun = true;
    if (options.url) argOpts.url = options.url;
    const args = uploadArgs(plan, argOpts);
    const command = formatCommand(bin, args, cwd);
    for (const w of plan.warnings) log(`[argus] warning: ${w}`);
    log(`[argus] ${plan.label}: ${plan.files.length} file(s) → set ${plan.artifactSetId}`);
    const renamedMaps = Object.keys(plan.generatedFor ?? {}).length;
    // `auto` never picks the CLI for a plan it cannot express: maps tied to their chunk only by
    // the sourceMappingURL comment (Turbopack) would be named after the map file and never resolve.
    const viaHttp = transport === 'http' || (transport === 'auto' && ((!options.exec && !env.ARGUS_BIN) || renamedMaps > 0));
    if (viaHttp) {
      const url = options.url ?? env.ARGUS_URL;
      if (!url) throw new Error('Argus: ARGUS_URL is not set (the server base URL, e.g. https://argus.example.com)');
      const http: Parameters<typeof uploadPlanOverHttp>[1] = { url, uploadKey: env.ARGUS_UPLOAD_KEY ?? '', log };
      if (options.dryRun) http.dryRun = true;
      if (options.fetch) http.fetch = options.fetch;
      let code = 0;
      let result: HttpUploadResult | undefined;
      let error: string | undefined;
      try {
        result = await uploadPlanOverHttp(plan, http);
      } catch (e) {
        error = e instanceof Error ? e.message : String(e);
        log(`[argus] ${error}`);
        code = 1;
      }
      results.push({ plan, command: `http upload → ${url}`, code, ...(result ? { http: result } : {}), ...(error ? { error } : {}) });
      if (code !== 0) break;
      continue;
    }
    if (renamedMaps > 0) log(`[argus] warning: ${plan.label}: ${renamedMaps} source map(s) are tied to their chunk only by its sourceMappingURL comment (Turbopack); the argus CLI names them after the map file, so their frames will not resolve — use the http transport`);
    const code = await exec(bin, args, { env, cwd });
    results.push({ plan, command, code });
    if (code !== 0) break;
  }
  return results;
}
