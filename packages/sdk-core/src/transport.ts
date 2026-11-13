import type { Transport, TransportOutcome, TransportRequest } from './adapters';
import type { BatchResponse } from './wire';

export interface Dsn {
  /** `https://host[:port]` (no trailing slash). */
  base: string;
  key: string;
}

/** `https://<ingest key>@<host>[:port]` → base + key (wire-v1 §1). */
export function parseDsn(dsn: string): Dsn {
  const m = /^(https?):\/\/([^@/:?#]+)@([^/?#@]+)\/?$/.exec(String(dsn).trim());
  if (!m) throw new Error('Argus: invalid DSN, expected https://<ingest key>@<host>[:port]');
  return { base: `${m[1]}://${m[3]}`, key: m[2]! };
}

export function eventsEndpoint(base: string): string {
  return `${base.replace(/\/+$/, '')}/v1/events`;
}

export function parseRetryAfter(value: string | null | undefined, nowMs: number): number | undefined {
  if (!value) return undefined;
  const v = value.trim();
  if (/^\d+(\.\d+)?$/.test(v)) return Math.max(0, Math.round(Number(v) * 1000));
  const t = Date.parse(v);
  return Number.isNaN(t) ? undefined : Math.max(0, t - nowMs);
}

/**
 * A failed `fetch` as a short code: Node's fetch (undici) names the reason in `cause.code`
 * (`dns:ENOTFOUND`, `tls:CERT_HAS_EXPIRED`, `refused:ECONNREFUSED` …); a browser hides it
 * (`fetch_failed`: CORS, an ad blocker, offline, DNS or TLS look the same to the page).
 */
export function networkErrorCode(e: unknown): string {
  const err = e as { name?: unknown; code?: unknown; cause?: { code?: unknown } } | undefined;
  const raw = err?.cause?.code ?? err?.code;
  const code = typeof raw === 'string' ? raw.replace(/[^A-Za-z0-9_]/g, '').slice(0, 40) : '';
  if (code) {
    if (/^(ENOTFOUND|EAI_AGAIN|EAI_NONAME|EAI_FAIL)$/.test(code)) return `dns:${code}`;
    if (/CERT|SSL|TLS|SELF_SIGNED|UNABLE_TO_VERIFY|ALTNAME/.test(code)) return `tls:${code}`;
    if (code === 'ECONNREFUSED') return `refused:${code}`;
    if (/TIMEOUT|ETIMEDOUT/.test(code)) return `timeout:${code}`;
    return `network:${code}`;
  }
  return err?.name === 'AbortError' ? 'aborted' : 'fetch_failed';
}

/** Validates the shape of a 200 body; anything else is treated as an unknown delivery state. */
export function parseBatchResponse(json: unknown): BatchResponse | undefined {
  if (!json || typeof json !== 'object') return undefined;
  const r = json as Partial<BatchResponse>;
  if (!Array.isArray(r.results)) return undefined;
  for (const item of r.results) {
    if (!item || typeof item !== 'object' || typeof item.status !== 'string') return undefined;
  }
  return r as BatchResponse;
}

/* Minimal structural fetch types so core needs neither DOM nor Node typings. */
export interface FetchResponseLike {
  status: number;
  headers: { get(name: string): string | null };
  text(): Promise<string>;
}
export type FetchLike = (
  url: string,
  init: {
    method: string;
    headers: Record<string, string>;
    body: string | Uint8Array;
    keepalive?: boolean;
    signal?: unknown;
    credentials?: string;
    mode?: string;
    cache?: string;
  },
) => Promise<FetchResponseLike>;

export interface FetchTransportOptions {
  endpoint: string;
  ingestKey: string;
  /** MUST be the un-instrumented fetch so the SDK never observes its own ingest requests. */
  fetch: FetchLike;
  /** Optional gzip; return undefined to send uncompressed. */
  gzip?: (body: string) => Promise<Uint8Array | undefined>;
  /** Bodies smaller than this are sent uncompressed. Default 1024. */
  gzipMinBytes?: number;
  /** Extra static headers (never include user credentials). */
  headers?: Record<string, string>;
  now?: () => number;
}

export function createFetchTransport(opts: FetchTransportOptions): Transport {
  const now = opts.now ?? (() => Date.now());
  return {
    async send(req: TransportRequest): Promise<TransportOutcome> {
      const headers: Record<string, string> = {
        ...opts.headers,
        'Content-Type': 'application/json',
        Authorization: `Bearer ${opts.ingestKey}`,
      };
      let body: string | Uint8Array = req.body;
      if (opts.gzip && !req.keepalive && req.body.length >= (opts.gzipMinBytes ?? 1024)) {
        try {
          const z = await opts.gzip(req.body);
          if (z) {
            body = z;
            headers['Content-Encoding'] = 'gzip';
          }
        } catch {
          /* send uncompressed */
        }
      }
      const g = globalThis as unknown as {
        AbortController?: new () => { signal: unknown; abort(): void };
        setTimeout(fn: () => void, ms: number): unknown;
        clearTimeout(h: unknown): void;
      };
      const ctrl = typeof g.AbortController === 'function' ? new g.AbortController() : undefined;
      let timedOut = false;
      let timer: unknown;
      const timeout = new Promise<'timeout'>((resolve) => {
        timer = g.setTimeout(() => {
          timedOut = true;
          try {
            ctrl?.abort();
          } catch {
            /* ignore */
          }
          resolve('timeout');
        }, req.timeoutMs);
      });
      try {
        const res = await Promise.race([
          opts.fetch(opts.endpoint, {
            method: 'POST',
            headers,
            body,
            keepalive: req.keepalive === true ? true : undefined,
            signal: ctrl?.signal,
            credentials: 'omit',
            mode: 'cors',
            cache: 'no-store',
          }),
          timeout,
        ]);
        if (res === 'timeout') return { type: 'network_error', timeout: true };
        const retryAfterMs = parseRetryAfter(res.headers?.get?.('retry-after'), now());
        if (res.status !== 200) {
          return retryAfterMs === undefined
            ? { type: 'response', status: res.status }
            : { type: 'response', status: res.status, retryAfterMs };
        }
        let parsed: BatchResponse | undefined;
        try {
          parsed = parseBatchResponse(JSON.parse(await res.text()));
        } catch {
          parsed = undefined;
        }
        return parsed ? { type: 'response', status: 200, response: parsed } : { type: 'response', status: 200 };
      } catch (e) {
        return { type: 'network_error', timeout: timedOut, message: networkErrorCode(e) };
      } finally {
        g.clearTimeout(timer);
      }
    },
  };
}
