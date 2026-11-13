/**
 * The upload step `withArgus` runs at the end of a production Next build: browser and server
 * source maps go to their two artifact sets, then the browser maps are removed from the output.
 * Kept apart from the config helper so it can be tested without Next.
 */
import { rmSync } from 'node:fs';
import { browserSourceMaps, planNext, type NextPlanOptions } from './collect';
import { CommitsNotSupportedError, NotAGitRepositoryError, uploadCommits, type CommitIdentity, type UploadCommitsOptions, type UploadCommitsResult } from './commits';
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
  /** The release of this build, for the manifests and the commit upload. Default `ARGUS_RELEASE`. */
  release?: string | undefined;
  /**
   * Commit metadata of the build's range, uploaded after the source maps (`false`: never).
   * Needs a release name.
   */
  commits?: { identity?: CommitIdentity | undefined; pathPrefix?: string | undefined } | false;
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
  /** What the commit upload did; absent when it was off, skipped or failed. */
  commits?: UploadCommitsResult;
  commitsError?: string;
}

/** Never rejects with `onUploadError: 'warn'`: a monitoring outage must not block a deploy. */
export async function uploadNextBuild(options: NextUploadOptions): Promise<NextUploadResult> {
  const env = options.env ?? process.env;
  const log = options.log ?? ((line: string) => console.log(line));
  const uploaded: string[] = [];
  const release = options.release ?? env.ARGUS_RELEASE;
  let error: string | undefined;
  try {
    const missing = ['ARGUS_URL', 'ARGUS_UPLOAD_KEY'].filter((k) => !env[k]);
    if (missing.length > 0) throw new Error(`${missing.join(' and ')} not set`);
    if (!options.artifactSetId) throw new Error('no artifact set id (set ARGUS_ARTIFACT_SET_ID or the artifactSetId option)');
    const plan: NextPlanOptions = { projectDir: options.projectDir, distDir: options.distDir, artifactSetId: options.artifactSetId };
    if (options.serverArtifactSetId) plan.serverArtifactSetId = options.serverArtifactSetId;
    if (options.urlPrefix !== undefined) plan.urlPrefix = options.urlPrefix;
    if (release) plan.release = release;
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
  // Commits are uploaded once the artifacts are in: a server that just refused or missed those
  // is not asked again. Same failure policy; outside a git checkout there is nothing to send.
  let commits: UploadCommitsResult | undefined;
  let commitsError: string | undefined;
  if (!error && options.commits !== false) {
    const wanted = options.commits ?? {};
    try {
      if (!release) {
        log('[argus] commit metadata was not uploaded: no release name (set ARGUS_RELEASE to the release your SDK reports); suspect commits are answered per release');
      } else {
        const identity = wanted.identity ?? env.ARGUS_COMMIT_IDENTITY;
        if (identity !== undefined && identity !== 'none' && identity !== 'name' && identity !== 'name+email') throw new Error(`unknown commit identity "${identity}" (none, name or name+email)`);
        const upload: UploadCommitsOptions = { url: env.ARGUS_URL ?? '', uploadKey: env.ARGUS_UPLOAD_KEY ?? '', release, cwd: options.projectDir, platform: 'web', log };
        if (identity) upload.identity = identity;
        if (wanted.pathPrefix !== undefined) upload.pathPrefix = wanted.pathPrefix;
        if (env.ARGUS_ENVIRONMENT) upload.environment = env.ARGUS_ENVIRONMENT;
        if (options.fetch) upload.fetch = options.fetch;
        commits = await uploadCommits(upload);
      }
    } catch (e) {
      const message = (e instanceof Error ? e.message : String(e)).replace(/^Argus: /, '');
      // Nothing to send, or nowhere to send it: not a failure of this build.
      if (e instanceof NotAGitRepositoryError || e instanceof CommitsNotSupportedError) {
        log(`[argus] commit metadata was not uploaded: ${message}`);
      } else {
        commitsError = message;
        if (options.onUploadError === 'fail') throw new Error(`Argus: commit upload failed: ${message}`);
        log(`[argus] warning: commit upload failed, the build continues (onUploadError: 'fail' stops it): ${message}`);
      }
    }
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
  if (commits) result.commits = commits;
  if (commitsError) result.commitsError = commitsError;
  return result;
}
