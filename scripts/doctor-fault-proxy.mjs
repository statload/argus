#!/usr/bin/env node
// A reverse proxy that breaks ONE thing, for scripts/doctor-real-e2e.sh (G5):
//
//   node scripts/doctor-fault-proxy.mjs <listen port> <target base URL> <mode>
//
//   csp                adds `Content-Security-Policy: connect-src 'self'` to HTML answers (the page
//                      may then talk to its own origin only, not to Argus)
//   strip-traceparent  drops the `traceparent` request header (a CDN / proxy that forwards only
//                      known headers): the browser → backend trace link breaks
//   block-cors         answers every CORS preflight 403 without Access-Control-* headers (a proxy
//                      in front of Argus that allows no foreign origin)
//
// Everything else passes through unchanged.
import http from 'node:http';

const [port, target, mode] = process.argv.slice(2);
if (!port || !target || !['csp', 'strip-traceparent', 'block-cors'].includes(mode)) {
  console.error('usage: doctor-fault-proxy.mjs <port> <target> csp|strip-traceparent|block-cors');
  process.exit(2);
}
const to = new URL(target);

http
  .createServer((req, res) => {
    if (mode === 'block-cors' && req.method === 'OPTIONS') {
      res.writeHead(403, { 'content-type': 'text/plain' });
      return res.end('origin not allowed');
    }
    const headers = { ...req.headers, host: to.host };
    if (mode === 'strip-traceparent') {
      delete headers.traceparent;
      delete headers.tracestate;
    }
    const up = http.request({ hostname: to.hostname, port: to.port, path: req.url, method: req.method, headers }, (r) => {
      const out = { ...r.headers };
      if (mode === 'csp' && String(r.headers['content-type'] ?? '').includes('text/html')) out['content-security-policy'] = "connect-src 'self'";
      res.writeHead(r.statusCode ?? 502, out);
      r.pipe(res);
    });
    up.on('error', (e) => {
      res.writeHead(502, { 'content-type': 'text/plain' });
      res.end(String(e));
    });
    req.pipe(up);
  })
  .listen(Number(port), '127.0.0.1', () => console.log(`doctor-fault-proxy ${mode} :${port} -> ${target}`));
