// CPU per recorded interaction in real (headless) Chromium: the browser SDK bundled with esbuild, a
// page of 200 buttons in forms, 5 000 trusted-equivalent calls of the collector's work
// (describeTarget + client.interaction) timed in the page. `node bench.mjs`
import { createRequire } from 'node:module';
import fs from 'node:fs';
const ROOT = new URL('../../..', import.meta.url).pathname.replace(/\/$/, '');
const require = createRequire(ROOT + '/examples/next-matrix/package.json');
const { chromium } = require('playwright');
const esb = require(ROOT + '/node_modules/.pnpm/esbuild@0.27.7/node_modules/esbuild');
fs.writeFileSync('<scratch>/bench-entry.js', `import { init, describeTarget, getClient } from '${ROOT}/packages/sdk-browser/dist/index.js';
window.__bench = (n) => {
  const client = init({ dsn: 'http://k@127.0.0.1:9', persist: false });
  const els = [...document.querySelectorAll('button, input')];
  const t0 = performance.now();
  for (let i = 0; i < n; i++) { const el = els[i % els.length]; client.interaction('ui.click', { target: describeTarget(el) }); }
  const t1 = performance.now();
  for (let i = 0; i < n; i++) describeTarget(els[i % els.length]);
  const t2 = performance.now();
  return { per_interaction_us: ((t1 - t0) * 1000) / n, describe_only_us: ((t2 - t1) * 1000) / n, recorder: getClient().getRecorder().classes.interaction };
};`);
await esb.build({ entryPoints: ['<scratch>/bench-entry.js'], bundle: true, minify: true, format: 'iife', outfile: '<scratch>/bench-out.js', logLevel: 'error' });
const forms = Array.from({ length: 40 }, (_, f) => `<form id="f${f}"><label for="e${f}">E-mail</label><input id="e${f}" type="email"><div><span><button type="button">Add to cart</button><button type="submit">Pay now</button><button aria-label="Delete">x</button><button data-testid="more">More</button></span></div></form>`).join('');
const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.setContent(`<!doctype html><body>${forms}<script>${fs.readFileSync('<scratch>/bench-out.js', 'utf8')}</script></body>`);
await page.evaluate(() => window.__bench(500)); // warm-up
const r = await page.evaluate(() => window.__bench(5000));
console.log(JSON.stringify(r));
await browser.close();
