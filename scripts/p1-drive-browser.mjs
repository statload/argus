// Clicks the fixture's buttons in a real (headless) Chrome and reports what the page logged.
import { spawn } from 'node:child_process';
const base = process.argv[2]; const out = process.argv[3];
const chrome = spawn('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', ['--headless=new', '--remote-debugging-port=9334', `--user-data-dir=${out}/profile-drive-${Date.now()}`, '--window-size=1200,800', 'about:blank'], { stdio: 'ignore' });
const sleep = ms => new Promise(r => setTimeout(r, ms));
let target; for (let i = 0; i < 50 && !target; i++) { await sleep(200); try { target = (await (await fetch('http://127.0.0.1:9334/json')).json()).find(t => t.type === 'page'); } catch {} }
const ws = new WebSocket(target.webSocketDebuggerUrl); await new Promise(r => ws.onopen = r);
let id = 0; const pending = new Map(); const net = [];
ws.onmessage = m => { const d = JSON.parse(m.data); if (d.id) pending.get(d.id)?.(d); else if (d.method === 'Network.responseReceived' && /8790|trpc/.test(d.params.response.url)) net.push(`${d.params.response.status} ${d.params.response.url.replace(/\?.*/, '')}`); };
const send = (method, params = {}) => new Promise(r => { pending.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
const evalJs = async e => (await send('Runtime.evaluate', { expression: e, returnByValue: true, awaitPromise: true })).result.result?.value;
await send('Network.enable'); await send('Page.enable');
for (const step of ['throw', 'reject', 'trpc', 'trpc-throw', 'action', 'render']) {
  await send('Page.navigate', { url: base + '/' }); await sleep(1500);
  await evalJs(`document.getElementById('${step}').click()`); await sleep(3500);
  console.log(step, '->', await evalJs(`(document.getElementById('log')?.textContent ?? '') + ' | ' + (document.getElementById('error-boundary')?.textContent ?? document.getElementById('global-error')?.textContent ?? '')`));
}
// A server-rendered failure viewed in the browser: the client only gets a digest.
await send('Page.navigate', { url: base + '/rsc-boom' }); await sleep(3000);
console.log('rsc-boom ->', await evalJs(`document.body.innerText.slice(0,120)`));
await sleep(6000); // let the 5 s flush timer run
console.log('network:', JSON.stringify([...new Set(net)]));
ws.close(); chrome.kill();
