/**
 * Runtime browser configuration for apps that build ONE image and deploy it to several
 * environments. `NEXT_PUBLIC_*` variables are inlined by `next build`, so they cannot differ
 * between staging and production; these helpers read the server's environment at request time
 * and hand the values to the browser through `<meta>` tags that `initClient()` from
 * `@getargus/browser/next` reads before hydration.
 *
 * Pure functions: no React, no `next`, no Node APIs — usable from a layout, a custom document,
 * and middleware on the Edge runtime (exported from both `/next` and `/next-edge`).
 */
import { parseDsn } from '@getargus/core';

/** Meta tag names; `@getargus/browser/next` reads exactly these. */
export const ARGUS_META = { dsn: 'argus-dsn', environment: 'argus-environment', release: 'argus-release' } as const;

export interface BrowserConfigOptions {
  /** Explicit DSN (wins over the environment). */
  dsn?: string;
  /** Default: `ARGUS_ENVIRONMENT`. `NODE_ENV` is not used: it is `production` on staging too. */
  environment?: string;
  /** Default: `ARGUS_RELEASE`. */
  release?: string;
  /**
   * Use `ARGUS_DSN` when `ARGUS_BROWSER_DSN` is unset. Default false: an ingest key is
   * public-grade, but a variable the operator set for the server is not published to every
   * visitor unless the app asks for it.
   */
  fallbackToServerDsn?: boolean;
  /** Environment to read (tests). Default `process.env`. */
  env?: Record<string, string | undefined>;
}

export interface ArgusBrowserConfig {
  dsn?: string;
  environment?: string;
  release?: string;
  /** Origin the browser SDK posts to (`https://host[:port]`), for CSP `connect-src`. */
  origin?: string;
}

function readEnv(options: BrowserConfigOptions): Record<string, string | undefined> {
  if (options.env) return options.env;
  try {
    return typeof process !== 'undefined' && process.env ? process.env : {};
  } catch {
    return {};
  }
}

const clean = (v: string | undefined): string | undefined => {
  const s = typeof v === 'string' ? v.trim() : '';
  return s ? s : undefined;
};

/**
 * What the browser SDK should use in THIS deployment, read when called (call it while rendering
 * a request, not at module scope). A missing or malformed DSN yields no `dsn` / `origin`: the
 * browser client then falls back to its build-time DSN or stays disabled. Never throws.
 */
export function argusBrowserConfig(options: BrowserConfigOptions = {}): ArgusBrowserConfig {
  const out: ArgusBrowserConfig = {};
  try {
    const env = readEnv(options);
    const dsn = clean(options.dsn) ?? clean(env.ARGUS_BROWSER_DSN) ?? (options.fallbackToServerDsn === true ? clean(env.ARGUS_DSN) : undefined);
    if (dsn) {
      try {
        out.origin = parseDsn(dsn).base;
        out.dsn = dsn;
      } catch {
        /* malformed: publish nothing rather than a value the browser SDK would reject */
      }
    }
    const environment = clean(options.environment) ?? clean(env.ARGUS_ENVIRONMENT);
    if (environment) out.environment = environment;
    const release = clean(options.release) ?? clean(env.ARGUS_RELEASE);
    if (release) out.release = release;
  } catch {
    /* configuration must never break a render */
  }
  return out;
}

export interface ArgusMetaTag {
  name: string;
  content: string;
}

/**
 * The config as `<meta>` attributes — `argusMetaTags().map((m) => <meta key={m.name} {...m} />)`
 * in the root layout's `<head>`. Empty when nothing is configured.
 */
export function argusMetaTags(options: BrowserConfigOptions = {}): ArgusMetaTag[] {
  const config = argusBrowserConfig(options);
  const tags: ArgusMetaTag[] = [];
  if (config.dsn) tags.push({ name: ARGUS_META.dsn, content: config.dsn });
  if (config.environment) tags.push({ name: ARGUS_META.environment, content: config.environment });
  if (config.release) tags.push({ name: ARGUS_META.release, content: config.release });
  return tags;
}

const escapeAttr = (s: string): string => s.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');

/** The same tags as an HTML string, for templates that are not React (escaped). */
export function argusMetaHtml(options: BrowserConfigOptions = {}): string {
  return argusMetaTags(options)
    .map((m) => `<meta name="${escapeAttr(m.name)}" content="${escapeAttr(m.content)}">`)
    .join('');
}

/**
 * The Argus origin for a CSP `connect-src` directive, from the same runtime config as the meta
 * tags; `undefined` when the browser SDK is not configured in this deployment.
 */
export function argusConnectSrc(options: BrowserConfigOptions = {}): string | undefined {
  return argusBrowserConfig(options).origin;
}
