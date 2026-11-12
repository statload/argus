/** W3C Trace Context helpers. Identifiers are never placed in `baggage`. */
import type { IdGenerator } from './adapters';

export interface TraceContext {
  trace_id: string;
  span_id: string;
  sampled?: boolean;
}

const RE_TRACEPARENT = /^([0-9a-f]{2})-([0-9a-f]{32})-([0-9a-f]{16})-([0-9a-f]{2})(?:-.*)?$/;

export function parseTraceparent(header: unknown): TraceContext | undefined {
  if (typeof header !== 'string') return undefined;
  const m = RE_TRACEPARENT.exec(header.trim().toLowerCase());
  if (!m) return undefined;
  const [, version, traceId, spanId, flags] = m;
  if (version === 'ff') return undefined;
  if (/^0+$/.test(traceId!) || /^0+$/.test(spanId!)) return undefined;
  // The incoming sampled flag is informational only; it never drives a local cost decision.
  return { trace_id: traceId!, span_id: spanId!, sampled: (parseInt(flags!, 16) & 1) === 1 };
}

export function formatTraceparent(ctx: TraceContext): string {
  return `00-${ctx.trace_id}-${ctx.span_id}-${ctx.sampled === false ? '00' : '01'}`;
}

/** New span in an existing trace, or a new root trace. */
export function generateTraceContext(ids: IdGenerator, parent?: { trace_id?: string }): TraceContext {
  return { trace_id: parent?.trace_id ?? ids.traceId(), span_id: ids.spanId(), sampled: true };
}

export type PropagationTarget = string | RegExp;

/** Extracts `scheme://host[:port]` without relying on the URL class (partial on Hermes). */
export function originOf(url: string): string | undefined {
  const m = /^([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)(?:[^/?#@]*@)?([^/?#]+)/.exec(url);
  return m ? (m[1]! + m[2]!).toLowerCase() : undefined;
}

export function hostOf(url: string): string | undefined {
  const o = originOf(url);
  return o ? o.slice(o.indexOf('://') + 3) : undefined;
}

/**
 * `traceparent` is injected only for allowlisted first-party origins. A string target matches
 * when it equals the request origin (`https://api.example.com`) or its host; a RegExp is tested
 * against the origin. Relative URLs resolve against `baseOrigin` (same-origin).
 */
export function shouldPropagate(url: string, targets: readonly PropagationTarget[], baseOrigin?: string): boolean {
  const origin = originOf(url) ?? (baseOrigin ? baseOrigin.toLowerCase() : undefined);
  if (!origin) return false;
  const host = origin.slice(origin.indexOf('://') + 3);
  for (const t of targets) {
    if (typeof t === 'string') {
      const s = t.toLowerCase().replace(/\/+$/, '');
      if (s === origin || s === host) return true;
    } else {
      t.lastIndex = 0;
      if (t.test(origin)) return true;
    }
  }
  return false;
}

/** Headers to add to an outgoing first-party request; empty when the origin is not allowlisted. */
export function propagationHeaders(
  url: string,
  ctx: TraceContext,
  targets: readonly PropagationTarget[],
  baseOrigin?: string,
): { traceparent?: string } {
  return shouldPropagate(url, targets, baseOrigin) ? { traceparent: formatTraceparent(ctx) } : {};
}
