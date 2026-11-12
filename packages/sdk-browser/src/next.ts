/**
 * Next.js client helpers (`@getargus/browser/next`). No dependency on `next`.
 *
 * instrumentation-client.ts (Next >= 15.3):
 *   import { initClient } from '@getargus/browser/next';
 *   initClient(); // DSN: option → runtime <meta name="argus-dsn"> → NEXT_PUBLIC_ARGUS_DSN
 *   export { onRouterTransitionStart } from '@getargus/browser/next';
 *
 * On older supported versions import the same module from the earliest client entry
 * (before hydration).
 */
import { captureException, emit, getCaptureId, getClient, normalizePath, parseDsn, type ArgusClient } from '@getargus/core';
import { init, type BrowserOptions } from './index';

// No Node typings in this package: declare just what the inlined expression needs. The property
// access must stay literal (`process.env.NEXT_PUBLIC_ARGUS_DSN`) for the bundler to replace it.
declare const process: { env: Record<string, string | undefined> };
function nextPublicDsn(): string | undefined {
  try {
    return process.env.NEXT_PUBLIC_ARGUS_DSN;
  } catch {
    return undefined; // no `process` in this bundle and nothing was inlined
  }
}

/** The browser artifact set id `withArgus` (`@getargus/build-tools/next`) puts into Next's `env`. */
function nextPublicArtifactSetId(): string | undefined {
  try {
    return process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID || undefined; // literal: replaced by the bundler
  } catch {
    return undefined;
  }
}

/** Meta tag names written by `argusMetaTags()` from `@getargus/node/next`. */
export const ARGUS_META = { dsn: 'argus-dsn', environment: 'argus-environment', release: 'argus-release' } as const;

export interface RuntimeConfig {
  dsn?: string;
  environment?: string;
  release?: string;
}

/**
 * Reads the per-deployment config the server rendered into `<meta>` tags. Safe before hydration
 * (the tags are plain HTML, no React involved) and with no tags at all; a DSN that does not parse
 * is treated as absent. Never throws.
 */
export function readRuntimeConfig(doc: Document | undefined = typeof document === 'undefined' ? undefined : document): RuntimeConfig {
  const out: RuntimeConfig = {};
  if (!doc) return out;
  const read = (name: string): string | undefined => {
    try {
      // Not limited to `document.head`: a tag the framework has not hoisted yet still counts.
      const value = doc.querySelector(`meta[name="${name}"]`)?.getAttribute('content')?.trim();
      return value ? value : undefined;
    } catch {
      return undefined;
    }
  };
  const dsn = read(ARGUS_META.dsn);
  if (dsn) {
    try {
      parseDsn(dsn);
      out.dsn = dsn;
    } catch {
      /* malformed: fall through to the build-time DSN */
    }
  }
  const environment = read(ARGUS_META.environment);
  if (environment) out.environment = environment;
  const release = read(ARGUS_META.release);
  if (release) out.release = release;
  return out;
}

/** Where the DSN in use came from; also reported as the `dsn_source` capability in health. */
export type DsnSource = 'option' | 'meta' | 'build';

function resolve(input: BrowserOptions): { options: BrowserOptions; source: DsnSource | undefined } {
  const options: BrowserOptions = { ...input };
  let source: DsnSource | undefined = options.dsn || options.endpoint || options.transport ? 'option' : undefined;
  const runtime = readRuntimeConfig();
  if (!source && runtime.dsn) {
    options.dsn = runtime.dsn;
    source = 'meta';
  }
  if (!source) {
    // Next inlines this literal at build time; with no DSN anywhere the client stays disabled.
    const dsn = nextPublicDsn();
    if (dsn) {
      options.dsn = dsn;
      source = 'build';
    }
  }
  // The build's own id: without it the uploaded source maps are never matched to this bundle.
  if (options.artifactSetId === undefined) {
    const artifactSetId = nextPublicArtifactSetId();
    if (artifactSetId) options.artifactSetId = artifactSetId;
  }
  if (options.environment === undefined && runtime.environment) options.environment = runtime.environment;
  if (options.release === undefined && runtime.release) options.release = runtime.release;
  return { options, source };
}

function start(input: BrowserOptions): ArgusClient {
  const { options, source } = resolve(input);
  const client = init(options);
  if (client.enabled && source) client.setCapability('dsn_source', source);
  return client;
}

/**
 * Early client init; idempotent across fast refresh / duplicate imports. Never throws.
 *
 * DSN: explicit option → runtime `<meta name="argus-dsn">` (see `argusMetaTags()` in
 * `@getargus/node/next`) → `NEXT_PUBLIC_ARGUS_DSN` inlined at build time. `environment` and
 * `release` are taken from their meta tags when the options do not set them. `artifactSetId`
 * defaults to the build's `NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID` (set by `withArgus`).
 *
 * instrumentation-client runs before hydration, normally with the document's `<head>` already
 * parsed. If the document is still loading and no DSN was found anywhere, the lookup is repeated
 * once at `DOMContentLoaded` (a meta tag that streamed in after this script); the client returned
 * here is then the disabled one, and the global client is replaced when the tag is found.
 */
export function initClient(input: BrowserOptions = {}): ArgusClient {
  try {
    const existing = getClient();
    if (existing && existing.enabled && typeof window !== 'undefined') return existing;
    const client = start(input);
    if (!client.enabled && input.enabled !== false && typeof document !== 'undefined' && document.readyState === 'loading') {
      const retry = (): void => {
        try {
          if (!getClient()?.enabled && readRuntimeConfig().dsn) start(input);
        } catch {
          /* stay disabled */
        }
      };
      document.addEventListener('DOMContentLoaded', retry, { once: true });
    }
    return client;
  } catch {
    return init({ ...input, enabled: false });
  }
}

/** Re-export target for Next's `onRouterTransitionStart` hook: records the intent to navigate. */
export function onRouterTransitionStart(url: string, navigationType?: 'push' | 'replace' | 'traverse'): void {
  try {
    const path = url.replace(/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/?#]*/, '');
    emit({ kind: 'navigation', name: 'navigation.start', level: 'info', attributes: { to: normalizePath(path || '/'), navigation_type: navigationType } });
  } catch {
    /* never throw into the router */
  }
}

export type NextBoundaryKind = 'error' | 'global-error';

export interface NextErrorResult {
  /** Capture id of the client-side occurrence (undefined when the error is a server reflection). */
  captureId: string | undefined;
  /** Server digest to show to the user / support, when present. */
  digest: string | undefined;
  /** True when this was the client reflection of a server error and was NOT counted again. */
  correlated: boolean;
}

/**
 * Call from `error.tsx` / `global-error.tsx` (inside `useEffect`, keyed on `error`).
 *
 * An error with a `digest` is the browser-side reflection of a server render/action error that
 * the server SDK already reported through `onRequestError` with the same digest. It is NOT a
 * second occurrence: a `next.server_error.observed` event records that this client saw it, and
 * the digest is the correlation key. An error without digest is a real client error and is
 * captured once (shared capture id with the global listeners).
 */
export function captureNextError(error: (Error & { digest?: string }) | unknown, boundary: NextBoundaryKind = 'error'): NextErrorResult {
  try {
    const digest = typeof (error as { digest?: unknown } | null)?.digest === 'string' ? (error as { digest: string }).digest : undefined;
    if (digest) {
      // Only observe if no path has reported this instance as a client error already.
      const existing = getCaptureId(error);
      emit({
        kind: 'domain',
        name: 'next.server_error.observed',
        level: 'error',
        outcome: 'error',
        attributes: { digest: digest.slice(0, 128), boundary },
      });
      return { captureId: existing, digest, correlated: true };
    }
    const captureId = captureException(error, { mechanism: 'error_boundary', handled: true, attributes: { boundary } });
    return { captureId, digest: undefined, correlated: false };
  } catch {
    return { captureId: undefined, digest: undefined, correlated: false };
  }
}
