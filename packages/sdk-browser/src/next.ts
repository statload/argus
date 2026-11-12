/**
 * Next.js client helpers (`@argus-sdk/browser/next`). No dependency on `next`.
 *
 * instrumentation-client.ts (Next >= 15.3):
 *   import { initClient } from '@argus-sdk/browser/next';
 *   initClient({ dsn: process.env.NEXT_PUBLIC_ARGUS_DSN! });
 *   export { onRouterTransitionStart } from '@argus-sdk/browser/next';
 *
 * On older supported versions import the same module from the earliest client entry
 * (before hydration).
 */
import { captureException, emit, getCaptureId, getClient, normalizePath, type ArgusClient } from '@argus-sdk/core';
import { init, type BrowserOptions } from './index';

/** Early client init; idempotent across fast refresh / duplicate imports. */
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

export function initClient(input: BrowserOptions = {}): ArgusClient {
  const existing = getClient();
  if (existing && existing.enabled && typeof window !== 'undefined') return existing;
  const options: BrowserOptions = { ...input };
  // Next inlines this literal at build time; with no DSN anywhere the client stays disabled.
  const dsn = nextPublicDsn();
  if (!options.dsn && !options.endpoint && !options.transport && dsn) options.dsn = dsn;
  return init(options);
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
