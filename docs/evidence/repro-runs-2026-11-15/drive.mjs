// Plays users of a browser app with real (trusted) input in headless Chromium: one browser context
// (one session) per flow. `node drive.mjs <base> <flow> [<flow> …]`. A flow is steps separated by
// commas: `#id` / a bare id clicks, `fill:<selector>=<text>` types, `key:<selector>=<Key>` presses,
// `goto:/path` navigates, `offline:on|off`, `wait:<ms>`. Prints, per flow, the session id and page errors.
import { createRequire } from 'node:module';
const require = createRequire(new URL('../../../examples/next-matrix/package.json', import.meta.url));
const { chromium } = require('playwright');
const [base, ...flows] = process.argv.slice(2);
const browser = await chromium.launch({ headless: true });
const flushSel = process.env.FLUSH ?? '#flush';
for (const flow of flows) {
  const context = await browser.newContext({ locale: 'tr-TR', timezoneId: 'Europe/Istanbul' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(`${e.name}: ${e.message}`));
  await page.goto(base + (process.env.START ?? '/'));
  await page.waitForTimeout(800);
  for (const step of flow.split(',')) {
    if (step.startsWith('offline:')) await context.setOffline(step === 'offline:on');
    else if (step.startsWith('block:')) await page.route((u) => u.pathname.includes(step.slice(6)), (r) => r.abort());
    else if (step.startsWith('wait:')) await page.waitForTimeout(Number(step.slice(5)));
    else if (step.startsWith('goto:')) await page.goto(base + step.slice(5));
    else if (step.startsWith('fill:')) {
      const [sel, text] = step.slice(5).split('=');
      await page.fill(sel, text);
      await page.locator(sel).blur();
    } else if (step.startsWith('key:')) {
      const [sel, k] = step.slice(4).split('=');
      await page.press(sel, k);
    } else await page.click(step.startsWith('#') || step.includes('[') || step.includes('=') ? step : `#${step}`);
    await page.waitForTimeout(500);
  }
  await context.setOffline(false);
  const session = await page.evaluate(() => {
    try {
      return JSON.parse(sessionStorage.getItem('argus.session.v1') || '{}').id ?? null;
    } catch {
      return null;
    }
  });
  if (flushSel && (await page.locator(flushSel).count())) await page.click(flushSel);
  await page.waitForTimeout(2500);
  console.log(JSON.stringify({ flow, session, page_errors: errors }));
  await context.close();
}
await browser.close();
