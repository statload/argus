/** Runs upload plans through the Rust CLI (`argus artifacts upload`). */
import { spawn } from 'node:child_process';
import { formatCommand, uploadArgs, type UploadPlan } from './collect';

export interface RunResult {
  plan: UploadPlan;
  command: string;
  code: number;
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
    const code = await exec(bin, args, { env, cwd });
    results.push({ plan, command, code });
    if (code !== 0) break;
  }
  return results;
}
