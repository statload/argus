/**
 * Next.js server integration (`@getargus/node/next`). No dependency on `next`.
 *
 * instrumentation.ts:
 *   export async function register() {
 *     if (process.env.NEXT_RUNTIME === 'nodejs') {
 *       const { register } = await import('@getargus/node/next');
 *       register(); // ARGUS_DSN from the environment, artifact set id from the build (withArgus)
 *     }
 *   }
 *   export const onRequestError = async (...args) => {
 *     if (process.env.NEXT_RUNTIME === 'nodejs') {
 *       const { onRequestError } = await import('@getargus/node/next');
 *       return onRequestError(...args);
 *     }
 *   };
 *
 * Process capture guarantees are for the Node runtime only; the Edge runtime has no process/FS.
 */
import { captureException, flush, getClient, parseTraceparent, type ArgusClient, type CaptureOptions } from '@getargus/core';
import { init, type NodeOptions } from './index';
import { routeOf } from './route';
import { getHeader, type HeadersLike } from './spans';

// Runtime browser DSN (one image, several environments): meta tags + CSP origin.
export { ARGUS_META, argusBrowserConfig, argusConnectSrc, argusMetaHtml, argusMetaTags } from './browser-config';
export type { ArgusBrowserConfig, ArgusMetaTag, BrowserConfigOptions } from './browser-config';

export interface NextRequestInfo {
  path?: string;
  method?: string;
  headers?: HeadersLike;
}

export interface NextErrorContext {
  routerKind?: string; // 'Pages Router' | 'App Router'
  routePath?: string; // route template, e.g. /listings/[id]
  routeType?: string; // 'render' | 'route' | 'action' | 'middleware'
  renderSource?: string;
  revalidateReason?: string;
  renderType?: string;
}

export interface OnRequestErrorOptions {
  /** Request header names that may be recorded (lower-case). Default: none. Bodies are never recorded. */
  headerAllowlist?: string[];
  /**
   * Await a bounded flush before returning (serverless: the instance may freeze right after the
   * response). Default: true unless a durable `spoolDir` is configured.
   */
  awaitFlush?: boolean;
  flushTimeoutMs?: number;
}

let durableSpool = false;

/**
 * The server artifact set id of this build. `withArgus` puts it into Next's `env`, and Next
 * replaces this LITERAL when it compiles the SDK into the server bundle (the default). Where the
 * SDK is left external (`serverExternalPackages`) nothing is replaced and this reads the real
 * environment of the running server instead.
 */
function serverArtifactSetId(): string | undefined {
  try {
    return process.env.ARGUS_SERVER_ARTIFACT_SET_ID || undefined;
  } catch {
    return undefined;
  }
}

/**
 * Call from `register()` in instrumentation.ts (Node runtime). Returns undefined on Edge.
 * `artifactSetId` defaults to the build's server set id; an explicit option wins.
 */
export function register(input: NodeOptions = {}): ArgusClient | undefined {
  if (process.env.NEXT_RUNTIME === 'edge') return undefined;
  const options: NodeOptions = { ...input };
  if (options.artifactSetId === undefined) {
    const artifactSetId = serverArtifactSetId();
    if (artifactSetId) options.artifactSetId = artifactSetId;
  }
  durableSpool = !!options.spoolDir;
  const client = init(options);
  client.setCapability('next_request_error', true);
  return client;
}

export function createOnRequestError(options: OnRequestErrorOptions = {}) {
  return async function onRequestError(error: unknown, request: NextRequestInfo = {}, context: NextErrorContext = {}): Promise<void> {
    try {
      if (!getClient()?.enabled) return;
      const digest = (error as { digest?: unknown } | null)?.digest;
      const attributes: Record<string, unknown> = {
        route: context.routePath,
        router_kind: context.routerKind,
        route_type: context.routeType,
        render_source: context.renderSource,
        render_type: context.renderType,
        revalidate_reason: context.revalidateReason,
        runtime: process.env.NEXT_RUNTIME ?? 'nodejs',
        method: request.method,
        path: request.path ? routeOf(request.path) : undefined,
        // The digest is what the browser sees for this error; it is the client↔server join key.
        digest: typeof digest === 'string' ? digest.slice(0, 128) : undefined,
      };
      if (options.headerAllowlist?.length) {
        const headers: Record<string, string> = {};
        for (const name of options.headerAllowlist) {
          const v = getHeader(request.headers, name.toLowerCase());
          if (typeof v === 'string') headers[name.toLowerCase()] = v;
        }
        attributes.headers = headers; // still passes the scrubber (cookie/authorization → redacted)
      }
      const opts: CaptureOptions = { mechanism: 'next_request', handled: false, attributes };
      const remote = parseTraceparent(getHeader(request.headers, 'traceparent'));
      if (remote) {
        opts.traceId = remote.trace_id;
        opts.parentSpanId = remote.span_id;
      }
      const requestId = getHeader(request.headers, 'x-request-id');
      if (requestId) opts.requestId = requestId.slice(0, 128);
      // Same Error instance already reported by tRPC/another layer → shared capture id, no new event.
      captureException(error, opts);
      if (options.awaitFlush ?? !durableSpool) await flush({ timeoutMs: options.flushTimeoutMs ?? 2_000 });
    } catch {
      /* telemetry must never turn into a second request error */
    }
  };
}

/** Default handler: `export { onRequestError } from '@getargus/node/next'` (Node runtime only). */
export const onRequestError = createOnRequestError();
