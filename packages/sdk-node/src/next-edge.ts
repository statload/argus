/**
 * Edge-runtime entry (`@getargus/node/next-edge`): core only — no process capture, no
 * filesystem, memory spool with a bounded awaited flush. Use it from instrumentation.ts when
 * `process.env.NEXT_RUNTIME === 'edge'`.
 */
import { captureException, flush, getClient, init, normalizePath, parseTraceparent, type ArgusClient, type ArgusOptions, type CaptureOptions } from '@getargus/core';

// Middleware runs on Edge: the CSP origin / meta helpers must be importable from here too.
export { ARGUS_META, argusBrowserConfig, argusConnectSrc, argusMetaHtml, argusMetaTags } from './browser-config';
export type { ArgusBrowserConfig, ArgusMetaTag, BrowserConfigOptions } from './browser-config';

export function register(options: ArgusOptions): ArgusClient {
  const client = init({ platform: 'node', sdk: { name: 'argus-node-edge', version: '0.3.0' }, sessions: false, ...options });
  client.setCapability('uncaught_exception', false);
  client.setCapability('unhandled_rejection', 'not_covered');
  client.setCapability('durable_spool', false);
  client.setCapability('fatal_delivery', 'none');
  client.setCapability('next_request_error', true);
  return client;
}

export async function onRequestError(
  error: unknown,
  request: { path?: string; method?: string; headers?: { get?(name: string): string | null } | Record<string, string | string[] | undefined> } = {},
  context: { routerKind?: string; routePath?: string; routeType?: string; renderSource?: string } = {},
): Promise<void> {
  try {
    if (!getClient()?.enabled) return;
    const header = (name: string): string | undefined => {
      const h = request.headers as { get?: (n: string) => string | null } & Record<string, unknown>;
      if (!h) return undefined;
      if (typeof h.get === 'function') return h.get(name) ?? undefined;
      const v = h[name];
      return typeof v === 'string' ? v : Array.isArray(v) ? String(v[0]) : undefined;
    };
    const digest = (error as { digest?: unknown } | null)?.digest;
    const opts: CaptureOptions = {
      mechanism: 'next_request',
      handled: false,
      attributes: {
        route: context.routePath,
        router_kind: context.routerKind,
        route_type: context.routeType,
        render_source: context.renderSource,
        runtime: 'edge',
        method: request.method,
        path: request.path ? normalizePath(request.path) : undefined,
        digest: typeof digest === 'string' ? digest.slice(0, 128) : undefined,
      },
    };
    const remote = parseTraceparent(header('traceparent'));
    if (remote) {
      opts.traceId = remote.trace_id;
      opts.parentSpanId = remote.span_id;
    }
    const requestId = header('x-request-id');
    if (requestId) opts.requestId = requestId.slice(0, 128);
    captureException(error, opts);
    await flush({ timeoutMs: 2_000 });
  } catch {
    /* ignore */
  }
}
