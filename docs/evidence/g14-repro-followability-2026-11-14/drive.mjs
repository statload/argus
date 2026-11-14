// Drives examples/web-basic in headless Chrome over CDP: `node drive.mjs <base> <out> <flow> [<flow> …]`.
// A flow is a list of button ids separated by commas; each flow runs in a fresh page load.
// Prints, per flow, the page log and the page errors Chrome saw (the proof that a failure happened).
import { spawn } from 'node:child_process';
const [base, out, ...flows] = process.argv.slice(2);
const PORT = 57603;
const chrome = spawn('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  ['--headless=new', `--remote-debugging-port=${PORT}`, `--user-data-dir=${out}/profile-${Date.now()}`, '--window-size=1200,800', 'about:blank'], { stdio: 'ignore' });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let target;
for (let i = 0; i < 50 && !target; i++) {
  await sleep(200);
  try { target = (await (await fetch(`http://127.0.0.1:${PORT}/json`)).json()).find((t) => t.type === 'page'); } catch {}
}
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let id = 0;
const pending = new Map();
const pageErrors = [];
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.id) pending.get(d.id)?.(d);
  else if (d.method === 'Runtime.exceptionThrown') pageErrors.push(d.params.exceptionDetails.exception?.description?.split('\n')[0] ?? d.params.exceptionDetails.text);
};
const send = (method, params = {}) => new Promise((r) => { pending.set(++id, r); ws.send(JSON.stringify({ id, method, params })); });
const evalJs = async (e) => (await send('Runtime.evaluate', { expression: e, returnByValue: true, awaitPromise: true })).result.result?.value;
await send('Runtime.enable');
await send('Page.enable');
for (const flow of flows) {
  pageErrors.length = 0;
  await send('Page.navigate', { url: base + '/' });
  await sleep(1500);
  for (const step of flow.split(',')) {
    if (step.startsWith('offline:')) {
      await send('Network.emulateNetworkConditions', { offline: step === 'offline:on', latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      continue;
    }
    await evalJs(`document.getElementById('${step}').click()`);
    await sleep(600);
  }
  await evalJs(`document.getElementById('flush').click()`);
  await sleep(3000);
  console.log(JSON.stringify({ flow, log: await evalJs(`document.getElementById('log')?.textContent`), page_errors: [...pageErrors] }));
}
ws.close();
chrome.kill();
