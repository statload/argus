#!/usr/bin/env node
// A tiny stand-in for Argus ingest that answers `POST /v1/events` the way the server does
// (docs/protocol/wire-v1.md §7: HTTP 200, every event `accepted`, results keyed by event_id,
// `index` for an unparsable id) and counts what the SDK put on the wire. Used by the SDK cost
// scripts in this directory; nothing is stored.
//
//   node scripts/sdk-cost/ingest-sink.mjs --port 56441      # prints {"port":56441} when listening
//   curl -s http://127.0.0.1:56441/__stats                  # counters as JSON
//   curl -s -X POST http://127.0.0.1:56441/__reset          # zero the counters
//
// Counted per POST /v1/events: requests, body bytes as received (gzip-compressed when the SDK
// compressed it: @getargus/core gzips bodies of >= 1024 bytes when the platform has gzip, never a
// keepalive/beacon body), approximate request-head bytes (request line + raw header lines + CRLFs,
// i.e. HTTP/1.1 framing; TCP/TLS overhead is not included), decompressed body bytes, events, events
// by `kind`, and the response bytes sent back. CORS preflights (the browser SDK sends
// `Authorization`, so every cross-origin POST is preflighted unless cached) are counted apart.
// Beacons (`?key=…`, text/plain) are accepted the same way.
import http from 'node:http';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

function emptyStats() {
  return {
    requests: 0,
    gzip_requests: 0,
    body_bytes_wire: 0,
    body_bytes_decompressed: 0,
    header_bytes_approx: 0,
    response_bytes: 0,
    events: 0,
    events_by_kind: {},
    events_by_name: {},
    event_json_bytes_by_kind: {},
    preflights: 0,
    preflight_header_bytes_approx: 0,
    bad_requests: 0,
    first_request_at: null,
    last_request_at: null,
  };
}

/** Request line + header lines as sent, each with its CRLF, plus the blank line. */
function headBytes(req) {
  let n = Buffer.byteLength(`${req.method} ${req.url} HTTP/${req.httpVersion}\r\n`) + 2;
  for (let i = 0; i < req.rawHeaders.length; i += 2) n += Buffer.byteLength(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}\r\n`);
  return n;
}

const CORS = {
  'access-control-allow-origin': '*',
  'access-control-allow-methods': 'POST, OPTIONS',
  'access-control-allow-headers': 'authorization, content-type, content-encoding',
  // As the server (crates/server/src/ingest.rs); Chrome caps the preflight cache at 2 h.
  'access-control-max-age': '86400',
};

/**
 * Starts the sink. `port` 0 picks a free port. Returns { port, stats(), reset(), close() }.
 * `onBatch(batch, stats)` is called for every accepted batch (optional).
 */
export async function startSink({ port = 0, host = '127.0.0.1', onBatch } = {}) {
  let stats = emptyStats();
  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://sink');
    if (req.method === 'OPTIONS') {
      stats.preflights++;
      stats.preflight_header_bytes_approx += headBytes(req);
      res.writeHead(204, CORS).end();
      return;
    }
    if (url.pathname === '/__stats' && req.method === 'GET') {
      res.writeHead(200, { 'content-type': 'application/json', ...CORS }).end(JSON.stringify(stats));
      return;
    }
    if (url.pathname === '/__reset' && req.method === 'POST') {
      stats = emptyStats();
      res.writeHead(204, CORS).end();
      return;
    }
    if (url.pathname !== '/v1/events' || req.method !== 'POST') {
      res.writeHead(404, CORS).end();
      return;
    }
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const wire = Buffer.concat(chunks);
      const s = stats;
      s.requests++;
      s.header_bytes_approx += headBytes(req);
      s.body_bytes_wire += wire.length;
      const now = new Date().toISOString();
      s.first_request_at ??= now;
      s.last_request_at = now;
      let body = wire;
      const gz = /gzip/i.test(String(req.headers['content-encoding'] ?? ''));
      let batch;
      try {
        if (gz) {
          s.gzip_requests++;
          body = zlib.gunzipSync(wire);
        }
        s.body_bytes_decompressed += body.length;
        batch = JSON.parse(body.toString('utf8'));
        if (!batch || typeof batch !== 'object' || !Array.isArray(batch.events)) throw new Error('no events');
      } catch {
        s.bad_requests++;
        res.writeHead(400, { 'content-type': 'application/json', ...CORS }).end('{"error":"bad_request"}');
        return;
      }
      const defaults = batch.defaults ?? {};
      const results = batch.events.map((ev, index) => {
        const kind = String(ev?.kind ?? defaults.kind ?? 'unknown');
        s.events++;
        s.events_by_kind[kind] = (s.events_by_kind[kind] ?? 0) + 1;
        const name = typeof ev?.name === 'string' ? ev.name : `(${kind})`;
        s.events_by_name[name] = (s.events_by_name[name] ?? 0) + 1;
        // Uncompressed JSON of the event as it sits in the batch (fields hoisted into `defaults` excluded).
        s.event_json_bytes_by_kind[kind] = (s.event_json_bytes_by_kind[kind] ?? 0) + Buffer.byteLength(JSON.stringify(ev));
        return typeof ev?.event_id === 'string' && ev.event_id ? { event_id: ev.event_id, status: 'accepted' } : { event_id: null, index, status: 'accepted' };
      });
      try {
        onBatch?.(batch, s);
      } catch {
        /* observer errors never change the answer */
      }
      const out = JSON.stringify({ schema_version: 1, batch_id: batch.batch_id ?? null, results });
      s.response_bytes += Buffer.byteLength(out);
      res.writeHead(200, { 'content-type': 'application/json', ...CORS }).end(out);
    });
    req.on('error', () => res.destroy());
  });
  server.keepAliveTimeout = 30_000;
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, host, resolve);
  });
  return {
    port: server.address().port,
    stats: () => JSON.parse(JSON.stringify(stats)),
    reset: () => {
      stats = emptyStats();
    },
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}

/** Fetches the counters of a sink running in another process. */
export async function remoteStats(port, { reset = false } = {}) {
  const s = await (await fetch(`http://127.0.0.1:${port}/__stats`)).json();
  if (reset) await fetch(`http://127.0.0.1:${port}/__reset`, { method: 'POST' });
  return s;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const i = process.argv.indexOf('--port');
  const port = Number(i > 0 ? process.argv[i + 1] : (process.env.SINK_PORT ?? 0));
  const sink = await startSink({ port });
  console.log(JSON.stringify({ port: sink.port }));
  const stop = () => void sink.close().then(() => process.exit(0));
  process.on('SIGINT', stop);
  process.on('SIGTERM', stop);
}
