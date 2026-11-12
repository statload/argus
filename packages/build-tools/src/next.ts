/**
 * Next.js integration: `withArgus(nextConfig, { artifactSetId })`.
 *
 * The id reaches the bundles through Next's own `env` config (inlined at build time by the
 * bundler that also writes the source maps) — no DefinePlugin, no post-build patching.
 * Browser and server chunks live in different artifact sets (`web` / `node`).
 */
import { NEXT_PUBLIC_ENV, NEXT_SERVER_ENV, assertArtifactSetId, resolveArtifactSetId } from './ids';

type WebpackHook = (config: Record<string, unknown>, context: { isServer?: boolean; dev?: boolean; [key: string]: unknown }) => Record<string, unknown>;

export interface NextConfigLike {
  env?: Record<string, string | undefined>;
  productionBrowserSourceMaps?: boolean;
  webpack?: WebpackHook | null;
  [key: string]: unknown;
}

export interface NextArgusOptions {
  /** Artifact set of the browser chunks. Env `ARGUS_ARTIFACT_SET_ID_WEB` / `ARGUS_ARTIFACT_SET_ID` wins. */
  artifactSetId?: string;
  /** Artifact set of the server chunks. Default `<artifactSetId>-node` (env `ARGUS_ARTIFACT_SET_ID_NODE` wins). */
  serverArtifactSetId?: string;
  /** Emit browser source maps (`productionBrowserSourceMaps`). Default true. Delete them after upload — see README. */
  browserSourceMaps?: boolean;
  /**
   * webpack builds only: set `devtool = 'source-map'` for the production server compilation so
   * `.next/server/**.js.map` exists. Default false. Not applicable to Turbopack.
   */
  serverSourceMaps?: boolean;
  env?: Record<string, string | undefined>;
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

function apply<T extends NextConfigLike>(config: T, options: NextArgusOptions): T & NextConfigLike {
  const ids = nextArtifactSetIds(options);
  const out: NextConfigLike = { ...config, env: { ...config.env } };
  if (ids.web) out.env![NEXT_PUBLIC_ENV] = ids.web;
  if (ids.node) out.env![NEXT_SERVER_ENV] = ids.node;
  if (options.browserSourceMaps !== false && config.productionBrowserSourceMaps === undefined) out.productionBrowserSourceMaps = true;
  if (options.serverSourceMaps) {
    const previous = config.webpack;
    out.webpack = (webpackConfig, context) => {
      const next = typeof previous === 'function' ? previous(webpackConfig, context) : webpackConfig;
      if (context?.isServer && !context.dev) next.devtool = 'source-map';
      return next;
    };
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
      return result instanceof Promise ? result.then((c) => apply(c, options)) : apply(result, options);
    };
  }
  return apply(nextConfig, options);
}
