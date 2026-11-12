// Minimal expo-updates (protocol v1, no code signing) server for the OTA acceptance test.
// Serves whatever update `<dir>/current.json` points at:
//   { "id": "<uuid>", "createdAt": "<iso>", "runtimeVersion": "1.0.0", "bundle": "<absolute path to .hbc>" }
// Usage: node scripts/ota-test-server.mjs <dir> [port]
import { createServer } from 'node:http';
import { createHash } from 'node:crypto';
import { readFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';

const [dir, port = '8791'] = process.argv.slice(2);
const b64url = (buf) => buf.toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

createServer((req, res) => {
  const url = new URL(req.url, 'http://x');
  const statePath = join(dir, 'current.json');
  if (url.pathname.startsWith('/bundle/')) {
    const state = JSON.parse(readFileSync(statePath, 'utf8'));
    const all = [state, ...(state.history ?? [])];
    const hit = all.find((u) => url.pathname === `/bundle/${u.id}`);
    if (!hit) return void res.writeHead(404).end();
    res.writeHead(200, { 'content-type': 'application/javascript' }).end(readFileSync(hit.bundle));
    return;
  }
  if (url.pathname !== '/manifest') return void res.writeHead(404).end();
  if (!existsSync(statePath)) {
    // No update published: protocol v1 answers 204 so the app keeps running the embedded bundle.
    res.writeHead(204, { 'expo-protocol-version': '1', 'expo-sfv-version': '0', 'cache-control': 'private, max-age=0' }).end();
    return;
  }
  const state = JSON.parse(readFileSync(statePath, 'utf8'));
  const bundle = readFileSync(state.bundle);
  const manifest = {
    id: state.id,
    createdAt: state.createdAt,
    runtimeVersion: state.runtimeVersion,
    launchAsset: {
      hash: b64url(createHash('sha256').update(bundle).digest()),
      key: createHash('md5').update(bundle).digest('hex'),
      contentType: 'application/javascript',
      url: `http://${req.headers.host}/bundle/${state.id}`,
    },
    assets: [],
    metadata: {},
    extra: {},
  };
  const boundary = 'argus-ota-boundary';
  const body =
    `--${boundary}\r\ncontent-disposition: form-data; name="manifest"\r\ncontent-type: application/json; charset=utf-8\r\n\r\n` +
    `${JSON.stringify(manifest)}\r\n--${boundary}--\r\n`;
  res.writeHead(200, {
    'expo-protocol-version': '1',
    'expo-sfv-version': '0',
    'cache-control': 'private, max-age=0',
    'content-type': `multipart/mixed; boundary=${boundary}`,
  });
  res.end(body);
  console.log(`${new Date().toISOString()} manifest ${state.id} → ${req.headers['expo-platform']} rv=${req.headers['expo-runtime-version']} current=${req.headers['expo-current-update-id']}`);
}).listen(Number(port), '127.0.0.1', () => console.log(`ota test server on :${port}, dir ${dir}`));
