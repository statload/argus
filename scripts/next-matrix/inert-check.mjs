#!/usr/bin/env node
/**
 * A disabled browser SDK is inert, checked in a real browser: a production build of
 * examples/next-matrix, opened in Chromium (Playwright) in three ways —
 *
 *   off       `?argus=off`: the SDK is not started (the baseline);
 *   no-dsn    the server renders no DSN meta tag and the build has none: `initClient()` runs disabled;
 *   withheld  a DSN (pointing at a local recorder) and `?consent=withheld`.
 *
 * (`enabled: false` is not a switch of the example: packages/sdk-browser/test/inert.test.ts.)
 *
 * Each run loads `/`, navigates on the client (`/work`, `/work/next`) and reloads; then, through the
 * Chrome DevTools Protocol: no IndexedDB database, no localStorage / sessionStorage key and no
 * cookie exists for the origin, no request went to the DSN host, and the event listeners on
 * `window` / `document` and the patchable globals (fetch, XMLHttpRequest, history, console) are
 * exactly those of the `off` baseline.
 *
 *   node scripts/next-matrix/inert-check.mjs [--skip-build]
 *
 * Env: INERT_PORT (default 57710: the app; +1 the recording DSN host). Needs the workspace built
 * (`pnpm -r build`) and Playwright's Chromium. Exit code 1 on any finding.
 */
import { spawn, spawnSync } from 'node:child_process';
import http from 'node:http';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const APP = join(HERE, '..', '..', 'examples', 'next-matrix');
const pw = createRequire(join(APP, 'package.json'))('playwright');
const PORT = Number(process.env.INERT_PORT || 57710);
const DSN_PORT = PORT + 1;
const log = (m) => console.log(`${new Date().toISOString().slice(11, 19)} ${m}`);

if (!process.argv.includes('--skip-build')) {
  log('next build (examples/next-matrix)');
  const env = { ...process.env, ARGUS_DSN: '', ARGUS_BROWSER_DSN: '', NEXT_PUBLIC_ARGUS_DSN: '', ARGUS_URL: '', ARGUS_UPLOAD_KEY: '' };
  const r = spawnSync('npx', ['next', 'build'], { cwd: APP, env, stdio: 'inherit' });
  if (r.status !== 0) process.exit(1);
}

// The DSN host: records every request (there must be none).
const dsnHits = [];
const dsnServer = http.createServer((req, res) => {
  dsnHits.push(`${req.method} ${req.url}`);
  res.writeHead(204, { 'access-control-allow-origin': '*' }).end();
});
await new Promise((r) => dsnServer.listen(DSN_PORT, '127.0.0.1', r));

async function startApp(browserDsn) {
  const env = { ...process.env, ARGUS_DSN: '', ARGUS_BROWSER_DSN: browserDsn, NEXT_PUBLIC_ARGUS_DSN: '' };
  const child = spawn('npx', ['next', 'start', '-p', String(PORT)], { cwd: APP, env, stdio: ['ignore', 'pipe', 'pipe'] });
  for (let i = 0; i < 120; i++) {
    try {
      const res = await fetch(`http://127.0.0.1:${PORT}/`);
      if (res.status < 500) return child;
    } catch {
      /* not up yet */
    }
    await new Promise((r) => setTimeout(r, 500));
  }
  child.kill();
  throw new Error('next start did not answer');
}

const stop = (child) => new Promise((r) => (child.once('exit', r), child.kill()));

/** Listener types on window and document, as DevTools sees them. */
async function listeners(cdp) {
  const out = {};
  for (const target of ['window', 'document']) {
    const { result } = await cdp.send('Runtime.evaluate', { expression: target });
    const { listeners: list } = await cdp.send('DOMDebugger.getEventListeners', { objectId: result.objectId });
    out[target] = list.map((l) => `${l.type}${l.useCapture ? ':capture' : ''}`).sort();
  }
  return out;
}

async function visit(browser, query) {
  const context = await browser.newContext();
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  const origin = `http://127.0.0.1:${PORT}`;
  const requests = [];
  page.on('request', (r) => {
    if (new URL(r.url()).port === String(DSN_PORT)) requests.push(r.url());
  });
  await page.goto(`${origin}/${query}`, { waitUntil: 'load' });
  await page.waitForTimeout(800);
  await page.click('#to-work');
  await page.waitForURL('**/work');
  await page.waitForTimeout(800);
  await page.click('#work-nav');
  await page.waitForURL('**/work/next');
  await page.waitForTimeout(800);
  await page.goto(`${origin}/work${query}`, { waitUntil: 'load' });
  await page.waitForTimeout(1500);
  const { databaseNames } = await cdp.send('IndexedDB.requestDatabaseNames', { securityOrigin: origin });
  await cdp.send('DOMStorage.enable');
  const local = (await cdp.send('DOMStorage.getDOMStorageItems', { storageId: { securityOrigin: origin, isLocalStorage: true } })).entries.map((e) => e[0]);
  const session = (await cdp.send('DOMStorage.getDOMStorageItems', { storageId: { securityOrigin: origin, isLocalStorage: false } })).entries.map((e) => e[0]);
  const cookies = (await context.cookies(origin)).map((c) => c.name);
  const globals = await page.evaluate(() => {
    const native = (f) => typeof f === 'function' && Function.prototype.toString.call(f).includes('[native code]');
    return {
      fetch: native(window.fetch),
      xhrOpen: native(XMLHttpRequest.prototype.open),
      xhrSend: native(XMLHttpRequest.prototype.send),
      pushState: native(history.pushState),
      replaceState: native(history.replaceState),
      consoleError: native(console.error),
      consoleWarn: native(console.warn),
      argusClient: (() => {
        const slot = globalThis[Symbol.for('argus.client')];
        return slot?.client ? { enabled: slot.client.enabled, active: slot.client.active, disabledReason: slot.client.disabledReason } : null;
      })(),
    };
  });
  const l = await listeners(cdp);
  await context.close();
  return { databaseNames, local, session, cookies, requests, globals, listeners: l };
}

const findings = [];
const browser = await pw.chromium.launch();
try {
  let app = await startApp('');
  const off = await visit(browser, '?argus=off');
  const noDsn = await visit(browser, '');
  await stop(app);
  app = await startApp(`http://argus_pk_inertcheck@127.0.0.1:${DSN_PORT}`);
  const withheld = await visit(browser, '?consent=withheld');
  await stop(app);
  const report = { off, 'no-dsn': noDsn, withheld };
  for (const [name, r] of Object.entries(report)) {
    log(`${name}: client ${JSON.stringify(r.globals.argusClient)}; IndexedDB ${JSON.stringify(r.databaseNames)}; localStorage ${JSON.stringify(r.local)}; sessionStorage ${JSON.stringify(r.session)}; cookies ${JSON.stringify(r.cookies)}; DSN requests ${r.requests.length}`);
    const own = (keys) => keys.filter((k) => /^argus/i.test(k));
    if (r.databaseNames.length) findings.push(`${name}: IndexedDB ${r.databaseNames.join(', ')}`);
    if (own(r.local).length) findings.push(`${name}: localStorage ${own(r.local).join(', ')}`);
    if (own(r.session).length) findings.push(`${name}: sessionStorage ${own(r.session).join(', ')}`);
    if (own(r.cookies).length) findings.push(`${name}: cookie ${own(r.cookies).join(', ')}`);
    if (r.requests.length) findings.push(`${name}: ${r.requests.length} request(s) to the DSN host`);
    if (name === 'off') continue;
    for (const [k, v] of Object.entries(r.globals)) if (k !== 'argusClient' && v !== off.globals[k]) findings.push(`${name}: ${k} patched`);
    for (const t of ['window', 'document']) {
      const count = (list) => list.reduce((m, x) => m.set(x, (m.get(x) ?? 0) + 1), new Map());
      const base = count(off.listeners[t]);
      const extra = [...count(r.listeners[t])].filter(([x, n]) => n > (base.get(x) ?? 0)).map(([x, n]) => `${x} ×${n - (base.get(x) ?? 0)}`);
      if (extra.length) findings.push(`${name}: ${t} listeners beyond the baseline: ${extra.join(', ')}`);
    }
  }
  if (noDsn.globals.argusClient?.enabled !== false) findings.push(`no-dsn: the client is not the disabled one (${JSON.stringify(noDsn.globals.argusClient)})`);
  if (withheld.globals.argusClient?.enabled !== true || withheld.globals.argusClient?.active !== false) findings.push(`withheld: expected an enabled, inactive client (${JSON.stringify(withheld.globals.argusClient)})`);
  if (dsnHits.length) findings.push(`DSN host received ${dsnHits.length} request(s): ${dsnHits.slice(0, 3).join('; ')}`);
} finally {
  await browser.close();
  dsnServer.close();
}
if (findings.length) {
  console.error(`\nFAILED:\n  ${findings.join('\n  ')}`);
  process.exit(1);
}
log('inert check passed: nothing stored, listened to, patched or sent with ?argus=off, without a DSN and with consent withheld');
