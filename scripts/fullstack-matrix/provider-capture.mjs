// Loopback recorder between Argus triage and the model provider: what exactly does Argus send?
// Argus is pointed at it with ARGUS_TRIAGE_ANTHROPIC_BASE_URL=http://127.0.0.1:<port> (http is
// allowed on loopback only, ADR 0008); every request is forwarded unchanged to the real API and
// its BODY and the response's usage are written to <dir>/<n>-request.json / <n>-response.json.
// Request headers are forwarded but never written (they carry the provider key).
//
//   node scripts/fullstack-matrix/provider-capture.mjs <port> <dir> [upstream, default https://api.anthropic.com]
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';

const [port, dir, upstream = 'https://api.anthropic.com'] = process.argv.slice(2);
fs.mkdirSync(dir, { recursive: true });
const up = new URL(upstream);
let n = 0;
const totals = { requests: 0, input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };

http
  .createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const id = String(++n).padStart(4, '0');
      const body = Buffer.concat(chunks);
      fs.writeFileSync(path.join(dir, `${id}-request.json`), body);
      const headers = { ...req.headers, host: up.host };
      delete headers['accept-encoding']; // keep the response readable for the usage record
      const fwd = https.request({ host: up.hostname, port: up.port || 443, method: req.method, path: req.url, headers }, (r) => {
        const out = [];
        r.on('data', (c) => out.push(c));
        r.on('end', () => {
          const data = Buffer.concat(out);
          fs.writeFileSync(path.join(dir, `${id}-response.json`), data);
          try {
            const u = JSON.parse(data).usage ?? {};
            totals.requests++;
            for (const k of Object.keys(totals)) if (k !== 'requests') totals[k] += Number(u[k] ?? 0);
            fs.writeFileSync(path.join(dir, 'usage-totals.json'), JSON.stringify(totals, null, 1));
          } catch {
            /* not JSON */
          }
          const h = { ...r.headers };
          delete h['transfer-encoding'];
          h['content-length'] = String(data.length);
          res.writeHead(r.statusCode, h);
          res.end(data);
        });
      });
      fwd.on('error', (e) => {
        res.writeHead(502);
        res.end(String(e.message));
      });
      fwd.end(body);
    });
  })
  .listen(Number(port), '127.0.0.1', () => console.log(`capture listening ${port} → ${upstream}`));
