// A local ingest endpoint for the behaviour probes: answers every event `accepted` (wire-v1 §7) and
// keeps the decoded batches. Used by node-probe.* in the throwaway projects and in the monorepo.
import http from 'node:http';
import zlib from 'node:zlib';

export function startCapture() {
  const batches = [];
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      let body = Buffer.concat(chunks);
      if (req.headers['content-encoding'] === 'gzip') body = zlib.gunzipSync(body);
      let batch;
      try {
        batch = JSON.parse(body.toString('utf8'));
      } catch {
        res.writeHead(400).end();
        return;
      }
      batches.push({ path: req.url, auth: Boolean(req.headers.authorization || req.headers['x-argus-key'] || /key=/.test(req.url)), batch });
      const results = (batch.events ?? []).map((e) => ({ event_id: e.event_id, status: 'accepted' }));
      const out = JSON.stringify({ schema_version: 1, batch_id: batch.batch_id ?? null, results });
      res.writeHead(200, { 'content-type': 'application/json' }).end(out);
    });
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({ port: server.address().port, batches, close: () => new Promise((r) => server.close(r)) })));
}

const VALUE_KEYS = new Set(['kind', 'level', 'platform', 'name', 'type', 'schema_version', 'environment', 'release', 'handled', 'mechanism', 'outcome']);

/** The structure of a batch with every machine- and run-specific value replaced by its type. */
export function shape(value, key = '') {
  if (Array.isArray(value)) return key === 'frames' ? ['<frames>'] : value.map((v) => shape(v, key));
  if (value && typeof value === 'object') {
    const out = {};
    for (const k of Object.keys(value).sort()) out[k] = shape(value[k], k);
    return out;
  }
  if (key === 'version' || VALUE_KEYS.has(key) || key === 'value') return value;
  return typeof value;
}
