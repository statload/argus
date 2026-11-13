// Clicks the fixture's buttons in a real (headless) Chrome and reports what the page logged.
import { spawn } from 'node:child_process';
const base = process.argv[2]; const out = process.argv[3];
// Both overridable so two checkouts can run at once: Chrome's debugging port, and the Argus the app reports to.
const PORT = Number(process.env.CHROME_DRIVE_DEBUG_PORT ?? 9334);
const ingestPort = (() => { try { return new URL(process.env.ARGUS_URL ?? 'http://127.0.0.1:8790').port || '8790'; } catch { return '8790'; } })();
const watched = new RegExp(`:${ingestPort}/|trpc`);
const chrome = spawn('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', ['--headless=new', `--remote-debugging-port=${PORT}`, `--user-data-dir=${out}/profile-drive-${Date.now()}`, '--window-size=1200,800', 'about:blank'], { stdio: 'ignore' });
const sleep = ms => new Promise(r => setTimeout(r, ms));
let target; for (let i = 0; i < 50 && !target; i++) { await sleep(200); try { target = (await (await fetch(`http://127.0.0.1:${PORT}/json`)).json()).find(t => t.type === 'page'); } catch {} }
const ws = new WebSocket(target.webSocketDebuggerUrl); await new Promise(r => ws.onopen = r);
let id = 0; const pending = new Map(); const net = [];
ws.onmessage = m => { const d = JSON.parse(m.data); if (d.id) pending.get(d.id)?.(d); else if (d.method === 'Network.responseReceived' && watched.test(d.params.response.url)) net.push(`${d.params.response.status} ${d.params.response.url.replace(/\?.*/, '')}`); };
const send = (method, params = {}) => new Promise(r => { pending.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
const evalJs = async e => (await send('Runtime.evaluate', { expression: e, returnByValue: true, awaitPromise: true })).result.result?.value;
await send('Network.enable'); await send('Page.enable');
for (const step of ['throw', 'reject', 'trpc', 'trpc-throw', 'action', 'render']) {
  await send('Page.navigate', { url: base + '/' }); await sleep(1500);
  await evalJs(`document.getElementById('${step}').click()`); await sleep(3500);
  console.log(step, '->', await evalJs(`(document.getElementById('log')?.textContent ?? '') + ' | ' + (document.getElementById('error-boundary')?.textContent ?? document.getElementById('global-error')?.textContent ?? '')`));
}
// Flight recorder (ADR 0015). An error after activity: breadcrumbs, a state mark and flags, 132
// breadcrumbs against a budget of 100.
await send('Page.navigate', { url: base + '/' }); await sleep(1500);
await evalJs(`document.getElementById('recorder').click()`); await sleep(3500);
console.log('recorder ->', await evalJs(`document.getElementById('log')?.textContent`));
// Activity, a full page load of the same tab, then an error: the previous document's tail.
await send('Page.navigate', { url: base + '/' }); await sleep(1500);
await evalJs(`document.getElementById('seed').click()`); await sleep(300);
console.log('seed ->', await evalJs(`document.getElementById('log')?.textContent`));
await send('Page.reload'); await sleep(1500);
await evalJs(`document.getElementById('after-reload').click()`); await sleep(3500);
console.log('after-reload ->', await evalJs(`document.getElementById('log')?.textContent`));
// A server-rendered failure viewed in the browser: the client only gets a digest.
await send('Page.navigate', { url: base + '/rsc-boom' }); await sleep(3000);
console.log('rsc-boom ->', await evalJs(`document.body.innerText.slice(0,120)`));
await sleep(6000); // let the 5 s flush timer run
// Last, so that 50 000 breadcrumbs are in nobody's timeline: what recording costs in this Chrome.
await send('Page.navigate', { url: base + '/' }); await sleep(1500);
await evalJs(`document.getElementById('bench').click()`); await sleep(500);
console.log('recorder-bench ->', await evalJs(`document.getElementById('log')?.textContent`));
console.log('network:', JSON.stringify([...new Set(net)]));
ws.close(); chrome.kill();
