// Test proxy for "server committed, ACK lost" (RFC §23). Forwards everything to Argus. While the
// flag file exists, ingest requests are still forwarded and COMMITTED upstream, but the response
// is thrown away and the client connection is reset — exactly what a client sees when the
// network dies after the server accepted the batch.
// Usage: node scripts/ack-loss-proxy.mjs <listen port> <upstream port> <flag file>
import { createServer, request } from 'node:http';
import { existsSync } from 'node:fs';

const [listen, upstream, flag] = process.argv.slice(2);
createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    const up = request({ host: '127.0.0.1', port: Number(upstream), method: req.method, path: req.url, headers: req.headers }, (ur) => {
      const body = [];
      ur.on('data', (c) => body.push(c));
      ur.on('end', () => {
        const drop = req.url.startsWith('/v1/events') && req.method === 'POST' && existsSync(flag);
        const text = Buffer.concat(body).toString();
        const statuses = (text.match(/"status":"(\w+)"/g) ?? []).map((s) => s.slice(10, -1));
        console.log(`${new Date().toISOString()} ${req.method} ${req.url.split('?')[0]} → ${ur.statusCode} [${statuses.join(',')}] ${drop ? 'RESPONSE DROPPED' : 'delivered'}`);
        if (drop) return void res.socket?.destroy();
        res.writeHead(ur.statusCode ?? 502, ur.headers).end(Buffer.concat(body));
      });
    });
    up.on('error', () => res.writeHead(502).end());
    up.end(Buffer.concat(chunks));
  });
}).listen(Number(listen), '127.0.0.1', () => console.log(`ack-loss proxy :${listen} → :${upstream}`));
