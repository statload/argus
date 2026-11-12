// Emits: a handled error, a business operation (one success, one failure), and an HTTP server
// span whose handler fails. Run with: ARGUS_DSN=… node src/main.mjs
import http from 'node:http';
import { captureException, flush, getHealth, runWithContext, startOperation, track, wrapHttpHandler } from '@argus-sdk/node';
import { setup } from './setup.mjs';

const client = setup();
if (!client.enabled) {
  console.error('Argus client is disabled (invalid ARGUS_DSN?)');
  process.exit(2);
}

/* 1. handled error ------------------------------------------------------------------------- */
function parsePrice(input) {
  const n = Number(input);
  if (!Number.isFinite(n)) throw new TypeError(`not a price: ${input}`);
  return n;
}
try {
  parsePrice('12,50 TL');
} catch (err) {
  const captureId = captureException(err, { attributes: { field: 'price' } });
  console.log('handled error captured, capture_id =', captureId);
}

/* 2. operation: started → completed / failed, correlated by operation_id -------------------- */
async function submitOffer(listing, amount) {
  // There is no process-global user on a server: the subject lives in the request/job context.
  return runWithContext({ subject_id: 'user-42' }, async () => {
    const op = startOperation('offer.submit', { listing });
    try {
      await new Promise((r) => setTimeout(r, 20));
      if (amount > 1000) throw Object.assign(new Error('offer above limit'), { code: 'OFFER_LIMIT' });
      op.succeed({ amount });
    } catch (err) {
      op.fail(err.code ?? 'UNKNOWN', err); // offer.submit.failed + ONE linked error event
    }
    return op.operation_id;
  });
}
console.log('operation ok     →', await submitOffer('L1', 250));
console.log('operation failed →', await submitOffer('L2', 5000));

/* 3. HTTP server span with a failing handler --------------------------------------------------- */
const server = http.createServer(
  wrapHttpHandler(async (req, res) => {
    try {
      if (req.url?.startsWith('/orders/')) throw new Error('database unavailable');
      res.writeHead(200, { 'content-type': 'application/json' }).end('{"ok":true}');
    } catch (err) {
      // Inside the wrapped handler the error is tied to the request's trace and request id.
      captureException(err, { handled: false, mechanism: 'explicit' });
      res.writeHead(500, { 'content-type': 'application/json' }).end('{"error":"internal"}');
    }
  }),
);
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
for (const path of ['/health', '/orders/1234?expand=items']) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, { headers: { 'x-request-id': `req-${Date.now()}` } });
  console.log(`GET ${path} →`, res.status);
}
await new Promise((resolve) => server.close(resolve));

track('example.finished', { script: 'main' });

/* deliver ------------------------------------------------------------------------------------ */
const delivered = await flush(5000);
const health = await getHealth();
console.log(delivered ? 'flushed' : 'flush timed out (events stay in .argus-spool and go out on the next run)');
console.log('health:', JSON.stringify({ delivered: health.delivered, queue_depth: health.queue_depth, dropped: health.dropped, last_failure: health.last_failure ?? null, storage: health.storage }));
process.exit(delivered && health.queue_depth === 0 ? 0 : 1);
