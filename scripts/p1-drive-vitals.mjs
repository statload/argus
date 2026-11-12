// Web Vitals in a real (headless) Chrome: loads the fixture, performs TRUSTED input through the
// DevTools protocol (synthetic `.click()` creates no Event Timing interaction), then ends each
// page view a different way. Every scenario runs in its own Chrome process and profile, and that
// process is killed afterwards: a report that reached Argus was delivered while the page was
// going away, not replayed from IndexedDB by a later page load.
//
// Writes <out>/vitals-scenarios.json: scenario → { session_id, … } for scripts/p1-real-e2e-check.py.
import { spawn } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const base = process.argv[2];
const out = process.argv[3];
const CHROME = process.env.CHROME_BIN ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const PORT = Number(process.env.CHROME_DEBUG_PORT ?? 9335);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function withChrome(name, fn) {
  const chrome = spawn(CHROME, ['--headless=new', `--remote-debugging-port=${PORT}`, `--user-data-dir=${out}/profile-vitals-${name}-${Date.now()}`, '--window-size=1200,800', '--no-first-run', 'about:blank'], { stdio: 'ignore' });
  try {
    let version;
    for (let i = 0; i < 50 && !version; i++) {
      await sleep(200);
      try {
        version = await (await fetch(`http://127.0.0.1:${PORT}/json/version`)).json();
      } catch {
        /* not up yet */
      }
    }
    if (!version) throw new Error('Chrome did not open its debugging port');
    const ws = new WebSocket(version.webSocketDebuggerUrl);
    await new Promise((resolve, reject) => {
      ws.onopen = resolve;
      ws.onerror = reject;
    });
    let id = 0;
    const pending = new Map();
    ws.onmessage = (m) => {
      const d = JSON.parse(m.data);
      if (d.id) pending.get(d.id)?.(d);
    };
    const send = (method, params = {}, sessionId) =>
      new Promise((resolve, reject) => {
        const n = ++id;
        pending.set(n, (d) => (d.error ? reject(new Error(`${method}: ${d.error.message}`)) : resolve(d.result)));
        ws.send(JSON.stringify({ id: n, method, params, ...(sessionId ? { sessionId } : {}) }));
      });
    const openTab = async (url) => {
      const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
      const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
      const tab = {
        targetId,
        send: (method, params) => send(method, params, sessionId),
        eval: async (expression) => (await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, sessionId)).result?.value,
        async goto(to) {
          await tab.send('Page.navigate', { url: to });
        },
        // A real pointer press + release at the element's centre: trusted, so it is an interaction.
        async click(selector) {
          const p = await tab.eval(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
          for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
            await tab.send('Input.dispatchMouseEvent', { type, x: p.x, y: p.y, button: type === 'mouseMoved' ? 'none' : 'left', buttons: type === 'mousePressed' ? 1 : 0, clickCount: type === 'mouseMoved' ? 0 : 1 });
            await sleep(30);
          }
        },
        async key(text) {
          const code = `Key${text.toUpperCase()}`;
          const vk = text.toUpperCase().charCodeAt(0);
          await tab.send('Input.dispatchKeyEvent', { type: 'keyDown', key: text, code, text, windowsVirtualKeyCode: vk });
          await sleep(30);
          await tab.send('Input.dispatchKeyEvent', { type: 'keyUp', key: text, code, windowsVirtualKeyCode: vk });
        },
        // What Chrome itself reports, read by an observer that is not the SDK's: the checker
        // compares the stored event against these. Call before any input (input ends LCP).
        chromeVitals: () =>
          tab.eval(`new Promise((resolve) => {
            const out = { ttfb: performance.getEntriesByType('navigation')[0]?.responseStart ?? null, fcp: performance.getEntriesByName('first-contentful-paint')[0]?.startTime ?? null, lcp: null, cls_sum: 0, shifts: 0 };
            new PerformanceObserver((l) => { const e = l.getEntries(); out.lcp = e[e.length - 1].startTime; }).observe({ type: 'largest-contentful-paint', buffered: true });
            new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) { out.cls_sum += e.value; out.shifts++; } }).observe({ type: 'layout-shift', buffered: true });
            setTimeout(() => resolve(out), 250);
          })`),
        sessionId: async () => tab.eval(`(() => { try { return JSON.parse(sessionStorage.getItem('argus.session.v1')).id ?? null; } catch { return null; } })()`),
        close: () => send('Target.closeTarget', { targetId }),
      };
      await tab.send('Page.enable');
      await tab.send('Runtime.enable');
      await tab.goto(url);
      return tab;
    };
    return await fn({ send, openTab });
  } finally {
    chrome.kill();
    await sleep(300);
  }
}

const result = {};
const note = (scenario, data) => {
  result[scenario] = data;
  console.log(`vitals ${scenario} ->`, JSON.stringify(data));
};

// 1. Full page load of `/`, real click + keypress, then the TAB IS CLOSED.
await withChrome('close', async ({ openTab }) => {
  const tab = await openTab(`${base}/`);
  await sleep(2500); // LCP candidate + the fixture's late banner (layout shift at ~400 ms)
  const chrome = await tab.chromeVitals();
  await tab.click('#work'); // handler blocks ~80 ms
  await sleep(600);
  await tab.click('#note');
  await sleep(200);
  await tab.key('a');
  await sleep(1200); // Event Timing entries are delivered after the next paint
  const session_id = await tab.sessionId();
  const page = await tab.eval(`({ work: document.getElementById('work').textContent, note: document.getElementById('note').value, banner: !!document.getElementById('banner'), dsn_meta: !!document.querySelector('meta[name="argus-dsn"]'), visibility: document.visibilityState })`);
  await tab.close();
  await sleep(3000);
  note('tab_close', { session_id, page, chrome });
});

// 2. Full load of `/`, CLIENT-SIDE navigation to /listings/42 (route_change report for `/`),
//    interaction on the new route, then the tab navigates away to another document.
await withChrome('soft', async ({ openTab }) => {
  const tab = await openTab(`${base}/`);
  await sleep(2500);
  await tab.click('#to-listing');
  await sleep(2000);
  const arrived = await tab.eval(`({ path: location.pathname, title: document.getElementById('listing-title')?.textContent ?? null, same_document: performance.getEntriesByType('navigation').length === 1 && performance.getEntriesByType('navigation')[0].name.endsWith('/') })`);
  await tab.click('#listing-work');
  await sleep(1200);
  const session_id = await tab.sessionId();
  await tab.goto('about:blank');
  await sleep(3000);
  note('route_change', { session_id, arrived });
});

// 3. Full load of a parameterised route, then the tab is HIDDEN without being unloaded
//    (another tab is opened in front of it).
await withChrome('hidden', async ({ openTab, send }) => {
  const tab = await openTab(`${base}/listings/7`);
  await sleep(2500);
  const chrome = await tab.chromeVitals();
  await tab.click('#listing-work');
  await sleep(1200);
  const session_id = await tab.sessionId();
  const other = await send('Target.createTarget', { url: 'about:blank' });
  await send('Target.activateTarget', { targetId: other.targetId });
  await sleep(1500);
  let visibility = await tab.eval('document.visibilityState');
  let how = 'tab switch';
  if (visibility !== 'hidden') {
    // Headless Chrome may keep background tabs "visible"; the lifecycle override is the fallback.
    await tab.send('Emulation.setFocusEmulationEnabled', { enabled: false }).catch(() => {});
    await tab.send('Page.setWebLifecycleState', { state: 'frozen' }).catch(() => {});
    await sleep(1500);
    visibility = await tab.eval('document.visibilityState').catch(() => 'unknown');
    how = 'Page.setWebLifecycleState(frozen)';
  }
  await sleep(2500);
  note('tab_hidden', { session_id, visibility, how, chrome });
});

// 4. A bounce: full load, no input at all, gone after 1.5 s — before the SDK's first timed flush
//    (5 s), so nothing of this visit has been sent or even confirmed as stored when it ends.
await withChrome('bounce', async ({ openTab }) => {
  const tab = await openTab(`${base}/listings/9`);
  await sleep(1500);
  const session_id = await tab.sessionId();
  await tab.goto('about:blank');
  await sleep(3000);
  note('bounce', { session_id });
});

writeFileSync(`${out}/vitals-scenarios.json`, JSON.stringify(result, null, 2));
