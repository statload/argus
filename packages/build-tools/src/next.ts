/**
 * Next.js integration: `withArgus(nextConfig, { artifactSetId })`.
 *
 * The id reaches the bundles through Next's own `env` config (inlined at build time by the
 * bundler that also writes the source maps) — no DefinePlugin, no post-build patching.
 * Browser and server chunks live in different artifact sets (`web` / `node`).
 *
 * Source maps are uploaded from `compiler.runAfterProductionCompile` (Next >= 15.4): Next calls
 * it once per `next build`, in the main process, after every compiler (server, edge, client;
 * webpack or Turbopack) has written its output and before type checking and static generation.
 * A webpack plugin would run once per compiler, in worker processes, with no "last one" signal.
 */
import { createRequire } from 'node:module';
import { join } from 'node:path';
import type { CommitIdentity } from './commits';
import { NEXT_PUBLIC_ENV, NEXT_SERVER_ENV, assertArtifactSetId, newArtifactSetId, resolveArtifactSetId } from './ids';
import { uploadNextBuild } from './next-upload';

// Loose on purpose: Next's own `NextConfig['webpack']` (any config, a context with required
// fields) must be assignable, or `withArgus(nextConfig)` does not type-check in next.config.ts.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type WebpackHook = (config: any, context: any) => any;
type AfterProductionCompile = (metadata: { projectDir: string; distDir: string }) => Promise<void>;

export interface NextConfigLike {
  env?: Record<string, string | undefined>;
  productionBrowserSourceMaps?: boolean;
  webpack?: WebpackHook | null;
  [key: string]: unknown;
}

export interface NextArgusOptions {
  /**
   * Artifact set of the browser chunks. Env `ARGUS_ARTIFACT_SET_ID_WEB` / `ARGUS_ARTIFACT_SET_ID` wins.
   * When neither is given and this build will upload, a fresh id is generated for the build.
   */
  artifactSetId?: string;
  /** Artifact set of the server chunks. Default `<artifactSetId>-node` (env `ARGUS_ARTIFACT_SET_ID_NODE` wins). */
  serverArtifactSetId?: string;
  /**
   * Emit browser source maps (`productionBrowserSourceMaps`). Default: true for a build that uploads
   * them, false otherwise (maps left in the output would be served publicly). Pass true when you
   * upload in a separate step with `argus-build upload next --delete-maps`.
   */
  browserSourceMaps?: boolean;
  /**
   * webpack builds only: set `devtool = 'source-map'` for the production server compilation so
   * `.next/server/**.js.map` exists. Default: true when this build uploads (a server set needs
   * its maps), else false. Turbopack writes server maps on its own.
   */
  serverSourceMaps?: boolean;
  /**
   * Upload source maps at the end of `next build`. `'auto'` (default): when `ARGUS_UPLOAD_KEY`
   * and `ARGUS_URL` are both set, otherwise nothing happens and nothing is printed. `true`: always
   * try (missing credentials are an upload error). `false`: never.
   */
  upload?: boolean | 'auto';
  /** A failed upload warns and the build continues (`'warn'`, default) or fails the build (`'fail'`). */
  onUploadError?: 'warn' | 'fail';
  /**
   * Upload commit metadata with the source maps, for suspect commits and code owners: the
   * commits since the previous build (ids, parents, author display name, time, subject, changed
   * paths and line ranges — never file contents) and the CODEOWNERS rules. Default: true for a
   * build that uploads. Needs a release name (`release`, else `ARGUS_RELEASE`) and a git checkout;
   * without either nothing is sent and one line says why.
   */
  uploadCommits?: boolean;
  /** The release exactly as your SDK reports it, written to the artifact sets and used for the commit upload (commit data is stored per release). Default `ARGUS_RELEASE`. */
  release?: string;
  /**
   * What is sent about commit authors (personal data of your contributors): `'name'` (default,
   * the display name), `'none'`, or `'name+email'`. Env `ARGUS_COMMIT_IDENTITY` when unset.
   */
  commitIdentity?: CommitIdentity;
  /** Directory of the app inside the repository (`apps/web`). Default: where the project directory is in the repository. */
  commitPathPrefix?: string;
  /**
   * Remove `.next/static/**.map` once the upload step is over, so the maps are not deployed and
   * served. Default: true when `withArgus` itself turned `productionBrowserSourceMaps` on, false
   * when you enabled it in your own config.
   */
  deleteBrowserMapsAfterUpload?: boolean;
  /** Public path of the browser chunks. Default: the path of `assetPrefix`, else `basePath`, + `/_next/`. */
  urlPrefix?: string;
  env?: Record<string, string | undefined>;
  /** Where upload progress and warnings go. Default `console.log`. */
  log?: (line: string) => void;
}

/** The pair of ids a Next build uses. */
export function nextArtifactSetIds(options: NextArgusOptions = {}): { web: string | undefined; node: string | undefined } {
  const env = options.env ?? process.env;
  // The generic variable names the browser set; the server set is derived unless given.
  const web = resolveArtifactSetId(options.artifactSetId, 'web', env);
  const nodeExplicit = env.ARGUS_ARTIFACT_SET_ID_NODE || options.serverArtifactSetId;
  const node = nodeExplicit ? assertArtifactSetId(nodeExplicit, 'server artifact set id') : web ? assertArtifactSetId(`${web}-node`, 'server artifact set id') : undefined;
  return { web, node };
}

const PHASE_PRODUCTION_BUILD = 'phase-production-build';
// Set in the environment so it is said once per build: Next evaluates the config again in each worker.
const WARNED_ENV = '__ARGUS_NEXT_UPLOAD_WARNED';
const WARNED_EXTERNAL_ENV = '__ARGUS_NEXT_EXTERNAL_WARNED';
const NODE_SDK = '@getargus/node';

/** True when the app tells Next not to compile the server SDK (then `env` values are not inlined into it). */
function serverSdkIsExternal(config: NextConfigLike): boolean {
  const lists = [config.serverExternalPackages, (config.experimental as { serverComponentsExternalPackages?: unknown } | undefined)?.serverComponentsExternalPackages];
  return lists.some((list) => Array.isArray(list) && list.includes(NODE_SDK));
}

/** Version of the `next` the project resolves, or undefined (then the hook is assumed to exist). */
function installedNextVersion(): [number, number] | undefined {
  try {
    const { version } = createRequire(join(process.cwd(), 'package.json'))('next/package.json') as { version?: string };
    const m = /^(\d+)\.(\d+)\./.exec(version ?? '');
    return m ? [Number(m[1]), Number(m[2])] : undefined;
  } catch {
    return undefined;
  }
}

/** `/_next/` below the path the browser loads chunks from. */
export function nextUrlPrefix(config: Record<string, unknown>): string {
  let base = typeof config.assetPrefix === 'string' && config.assetPrefix ? config.assetPrefix : typeof config.basePath === 'string' ? config.basePath : '';
  // An absolute assetPrefix (CDN): names in the set are paths, so only its path counts.
  if (/^https?:\/\//i.test(base)) {
    try {
      base = new URL(base).pathname;
    } catch {
      base = '';
    }
  }
  const path = base.replace(/^\/+|\/+$/g, '');
  return path ? `/${path}/_next/` : '/_next/';
}

function apply<T extends NextConfigLike>(config: T, options: NextArgusOptions, phase: string | undefined): T & NextConfigLike {
  const env = options.env ?? process.env;
  const mode = options.upload ?? 'auto';
  let uploads = mode === true || (mode === 'auto' && !!env.ARGUS_UPLOAD_KEY && !!env.ARGUS_URL);
  if (uploads) {
    const version = installedNextVersion();
    if (version && (version[0] < 15 || (version[0] === 15 && version[1] < 4))) {
      uploads = false;
      if (!env[WARNED_ENV]) {
        env[WARNED_ENV] = '1';
        (options.log ?? console.warn)(
          `[argus] source maps are not uploaded by this build: Next ${version.join('.')} has no compiler.runAfterProductionCompile (15.4+). Run \`argus-build upload next --delete-maps\` after \`next build\`.`,
        );
      }
    }
  }

  let ids = nextArtifactSetIds(options);
  // An object config is not told the phase. NODE_ENV=production also covers `next start`, where
  // the generated id is simply unused.
  const building = phase !== undefined ? phase === PHASE_PRODUCTION_BUILD : env.NODE_ENV === 'production';
  if (uploads && building && !ids.web) {
    // Kept in the environment: the build workers evaluate this config again and must compile
    // the same id into the bundles that the upload hook (main process) puts on the manifest.
    env.ARGUS_ARTIFACT_SET_ID_WEB = newArtifactSetId('next');
    ids = nextArtifactSetIds(options);
  }

  // register() from @getargus/node/next reads the server id from a literal that Next replaces
  // when it compiles the SDK (the default). Next 15.5 still compiles the instrumentation's import
  // of `@getargus/node/next` when the package is in serverExternalPackages (G8 matrix, build
  // `external`), but a setup that loads it uncompiled would lose the id: say once what then.
  if (ids.node && building && serverSdkIsExternal(config) && !env[WARNED_EXTERNAL_ENV]) {
    env[WARNED_EXTERNAL_ENV] = '1';
    (options.log ?? console.warn)(
      `[argus] note: ${NODE_SDK} is in serverExternalPackages. Next 15.5 still compiles instrumentation.ts's import of ${NODE_SDK}/next, which carries the server artifact set id; if your setup loads the SDK uncompiled, pass it in instrumentation.ts — register({ artifactSetId: process.env.${NEXT_SERVER_ENV} }) — or set ${NEXT_SERVER_ENV}=${ids.node} in the server's environment, or server errors of this build are not symbolicated.`,
    );
  }

  const out: NextConfigLike = { ...config, env: { ...config.env } };
  if (ids.web) out.env![NEXT_PUBLIC_ENV] = ids.web;
  if (ids.node) out.env![NEXT_SERVER_ENV] = ids.node;
  // Browser maps are public once deployed. They are switched on by default only for a build that
  // uploads (and then deletes) them; the separate-step flow asks for them with `browserSourceMaps: true`.
  const wantMaps = options.browserSourceMaps ?? uploads;
  const enabledMaps = wantMaps && config.productionBrowserSourceMaps === undefined;
  if (enabledMaps) out.productionBrowserSourceMaps = true;
  if (options.serverSourceMaps ?? uploads) {
    const previous = config.webpack;
    out.webpack = (webpackConfig: Record<string, unknown>, context: { isServer?: boolean; dev?: boolean } | undefined) => {
      const next = (typeof previous === 'function' ? previous(webpackConfig, context) : webpackConfig) as Record<string, unknown>;
      if (context?.isServer && !context.dev) next.devtool = 'source-map';
      return next;
    };
  }
  if (uploads) {
    const compiler = (config.compiler ?? {}) as { runAfterProductionCompile?: AfterProductionCompile; [key: string]: unknown };
    const previous = compiler.runAfterProductionCompile;
    const hook: AfterProductionCompile = async (metadata) => {
      if (typeof previous === 'function') await previous(metadata);
      const upload: Parameters<typeof uploadNextBuild>[0] = {
        projectDir: metadata.projectDir,
        distDir: metadata.distDir,
        artifactSetId: ids.web,
        serverArtifactSetId: ids.node,
        urlPrefix: options.urlPrefix ?? nextUrlPrefix(config),
        onUploadError: options.onUploadError ?? 'warn',
        deleteBrowserMaps: options.deleteBrowserMapsAfterUpload ?? enabledMaps,
        release: options.release,
        commits: options.uploadCommits === false ? false : { identity: options.commitIdentity, pathPrefix: options.commitPathPrefix },
        env,
      };
      if (options.log) upload.log = options.log;
      await uploadNextBuild(upload);
    };
    out.compiler = { ...compiler, runAfterProductionCompile: hook };
  }
  return out as T & NextConfigLike;
}

type ConfigFn<T> = (phase: string, context?: unknown) => T | Promise<T>;

/** Accepts a config object or a config function (sync or async), like other Next plugins. */
export function withArgus<T extends NextConfigLike>(nextConfig: (phase: string, context?: unknown) => Promise<T>, options?: NextArgusOptions): (phase: string, context?: unknown) => Promise<T & NextConfigLike>;
export function withArgus<T extends NextConfigLike>(nextConfig: (phase: string, context?: unknown) => T, options?: NextArgusOptions): (phase: string, context?: unknown) => T & NextConfigLike;
export function withArgus<T extends NextConfigLike>(nextConfig: T, options?: NextArgusOptions): T & NextConfigLike;
export function withArgus<T extends NextConfigLike>(nextConfig: T | ConfigFn<T>, options: NextArgusOptions = {}): unknown {
  if (typeof nextConfig === 'function') {
    return (phase: string, context?: unknown) => {
      const result = nextConfig(phase, context);
      return result instanceof Promise ? result.then((c) => apply(c, options, phase)) : apply(result, options, phase);
    };
  }
  return apply(nextConfig, options, undefined);
}
