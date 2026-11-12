/**
 * The upload step `withArgus` runs at the end of a production Next build: browser and server
 * source maps go to their two artifact sets, then the browser maps are removed from the output.
 * Kept apart from the config helper so it can be tested without Next.
 */
import { rmSync } from 'node:fs';
import { browserSourceMaps, planNext, type NextPlanOptions } from './collect';
import { runUploads, type RunOptions } from './upload';

export interface NextUploadOptions {
  projectDir: string;
  /** Absolute, or relative to `projectDir`. */
  distDir: string;
  artifactSetId: string | undefined;
  serverArtifactSetId?: string | undefined;
  urlPrefix?: string | undefined;
  /** `warn`: log and let the build continue. `fail`: reject, which fails the build. */
  onUploadError: 'warn' | 'fail';
  deleteBrowserMaps: boolean;
  env?: Record<string, string | undefined>;
  log?: (line: string) => void;
  fetch?: RunOptions['fetch'];
}

export interface NextUploadResult {
  ok: boolean;
  /** Artifact sets that ended up `ready`. */
  uploaded: string[];
  deletedMaps: number;
  error?: string;
}

/** Never rejects with `onUploadError: 'warn'`: a monitoring outage must not block a deploy. */
export async function uploadNextBuild(options: NextUploadOptions): Promise<NextUploadResult> {
  const env = options.env ?? process.env;
  const log = options.log ?? ((line: string) => console.log(line));
  const uploaded: string[] = [];
  let error: string | undefined;
  try {
    const missing = ['ARGUS_URL', 'ARGUS_UPLOAD_KEY'].filter((k) => !env[k]);
    if (missing.length > 0) throw new Error(`${missing.join(' and ')} not set`);
    if (!options.artifactSetId) throw new Error('no artifact set id (set ARGUS_ARTIFACT_SET_ID or the artifactSetId option)');
    const plan: NextPlanOptions = { projectDir: options.projectDir, distDir: options.distDir, artifactSetId: options.artifactSetId };
    if (options.serverArtifactSetId) plan.serverArtifactSetId = options.serverArtifactSetId;
    if (options.urlPrefix !== undefined) plan.urlPrefix = options.urlPrefix;
    if (env.ARGUS_RELEASE) plan.release = env.ARGUS_RELEASE;
    if (env.ARGUS_GIT_SHA) plan.gitSha = env.ARGUS_GIT_SHA;
    const run: RunOptions = {
      env,
      cwd: options.projectDir,
      // One line per chunk would bury the build log, and every Next build has runtime files
      // without a map; the per-set summary line stays.
      log: (line) => {
        if (!line.startsWith('[argus] uploading ') && !line.endsWith('without a source map were skipped')) log(line);
      },
    };
    if (options.fetch) run.fetch = options.fetch;
    const results = await runUploads(planNext(plan), run);
    for (const r of results) if (r.code === 0) uploaded.push(r.plan.artifactSetId);
    const failed = results.find((r) => r.code !== 0);
    if (failed) throw new Error(`${failed.plan.label} was not uploaded (${failed.command})`);
  } catch (e) {
    error = (e instanceof Error ? e.message : String(e)).replace(/^Argus: /, '');
    if (options.onUploadError === 'fail') {
      // Maps are left in place: the build stops here, nothing is deployed, and a retry
      // (`argus-build upload next`) can still find them.
      throw new Error(`Argus: source map upload failed: ${error}`);
    }
    log(`[argus] warning: source map upload failed, the build continues (onUploadError: 'fail' stops it): ${error}`);
  }
  // Also after a failed upload that only warned: that build goes on to be deployed, and maps
  // that exist only because of withArgus must not be served with it.
  let deletedMaps = 0;
  if (options.deleteBrowserMaps) {
    const maps = browserSourceMaps(options.projectDir, options.distDir);
    for (const m of maps) rmSync(m, { force: true });
    deletedMaps = maps.length;
    if (deletedMaps > 0) log(`[argus] removed ${deletedMaps} browser source map(s) from the build output${error ? ' (they were not uploaded: errors of this build stay unsymbolicated)' : ''}`);
  }
  const result: NextUploadResult = { ok: !error, uploaded, deletedMaps };
  if (error) result.error = error;
  return result;
}
