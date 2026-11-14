import { createFetchTransport, utf8Length, type FetchLike, type Transport, type TransportOutcome, type TransportRequest } from '@getargus/core';

/** fetch keepalive bodies are limited to 64 KiB per page (shared budget); stay below it. */
export const KEEPALIVE_MAX_BYTES = 48 * 1024;

export async function gzip(body: string): Promise<Uint8Array | undefined> {
  if (typeof CompressionStream === 'undefined' || typeof Blob === 'undefined' || typeof Response === 'undefined') {
    return undefined;
  }
  const stream = new Blob([body]).stream().pipeThrough(new CompressionStream('gzip'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

export interface BrowserTransportOptions {
  endpoint: string;
  ingestKey: string;
  /** The NATIVE fetch captured before instrumentation, so ingest calls are never observed. */
  fetch: FetchLike;
  sendBeacon?: (url: string, data: Blob) => boolean;
}

/**
 * fetch transport with gzip (CompressionStream when available). On a keepalive flush
 * (pagehide / hidden) it uses `fetch(..., { keepalive: true })` and falls back to
 * `sendBeacon`. A beacon being queued is NOT an ACK: the outcome is `unconfirmed`, the
 * records stay spooled and are resent later (the server dedups by event_id).
 */
export function createBrowserTransport(opts: BrowserTransportOptions): Transport {
  const inner = createFetchTransport({ endpoint: opts.endpoint, ingestKey: opts.ingestKey, fetch: opts.fetch, gzip });
  const beaconUrl = `${opts.endpoint}?key=${encodeURIComponent(opts.ingestKey)}`;
  const beacon = (body: string): TransportOutcome | undefined => {
    if (!opts.sendBeacon) return undefined;
    try {
      // text/plain keeps the beacon a CORS-safelisted request (no preflight).
      return opts.sendBeacon(beaconUrl, new Blob([body], { type: 'text/plain' })) ? { type: 'unconfirmed' } : undefined;
    } catch {
      return undefined;
    }
  };
  return {
    keepaliveMaxBytes: KEEPALIVE_MAX_BYTES,
    async send(req: TransportRequest): Promise<TransportOutcome> {
      if (req.beacon && utf8Length(req.body) <= 60 * 1024) {
        const queued = beacon(req.body);
        if (queued) return queued;
      }
      if (!req.keepalive) return inner.send(req);
      if (utf8Length(req.body) > 60 * 1024) {
        return beacon(req.body) ?? { type: 'network_error', message: 'keepalive_too_large' };
      }
      const outcome = await inner.send(req);
      if (outcome.type === 'network_error') return beacon(req.body) ?? outcome;
      return outcome;
    },
  };
}
