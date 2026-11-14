// Real-browser pass of the dashboard (G15) against a server started by server.sh and seeded by seed.py:
// every screen in its normal, empty, large and error states, a viewer's permission states, keyboard-only
// navigation of the investigation flow, at two widths. Writes JPEGs (quality 80) and checks.json into OUT.
//
//   PLAYWRIGHT_DIR=<dir containing playwright/> [CHROME=<chrome-headless-shell>] \
//     node scripts/dashboard-check/shots.mjs http://127.0.0.1:56701 docs/evidence/g15-dashboard-<date>
//
// A check that fails is recorded as failed in checks.json and the script exits 1; nothing is skipped silently.
import { createRequire } from 'node:module';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const require = createRequire(join(process.env.PLAYWRIGHT_DIR ?? '', 'playwright', 'index.js'));
const { chromium } = require('playwright');
const [, , BASE = 'http://127.0.0.1:56701', OUT = 'dashboard-shots'] = process.argv;
const PASSWORD = process.env.DC_PASSWORD ?? 'dashboard-check-pw';
const WIDTHS = [1280, 390];
mkdirSync(OUT, { recursive: true });

const checks = [];
function check(name, ok, detail = '') {
  checks.push({ name, ok: Boolean(ok), detail });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`);
}

const browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : {});

async function session(user, width) {
  const context = await browser.newContext({ viewport: { width, height: width < 600 ? 844 : 900 }, deviceScaleFactor: 1, reducedMotion: 'reduce' });
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(`${BASE}/login`);
  await page.getByLabel('E-mail').fill(`${user}@example.test`);
  await page.getByLabel('Password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Log in' }).click();
  await page.waitForSelector('nav[aria-label="Sections"]');
  return { context, page, errors };
}

/** Waits until no skeleton is left (every panel answered), then a short settle. */
async function settled(page) {
  await page.waitForLoadState('networkidle');
  await page.waitForFunction(() => document.querySelectorAll('.skeleton').length === 0, null, { timeout: 20_000 }).catch(() => {});
  await page.waitForTimeout(300);
}

async function shot(page, name, width, fullPage = true) {
  const file = `${name}-${width}.jpg`;
  await page.screenshot({ path: join(OUT, file), fullPage, type: 'jpeg', quality: 80 });
  return file;
}

const shown = async (page, text) => (await page.getByText(text, { exact: false }).count()) > 0;
/** Every text of `expect` (a string or a list) is on the page. */
const allShown = async (page, expect) => {
  for (const t of Array.isArray(expect) ? expect : [expect]) if (!(await shown(page, t))) return false;
  return true;
};

const SCREENS = [
  // [name, user, path, expected text, state]
  ['issues', 'owner', '/p/shop/issues', 'OfferLimitError', 'normal'],
  // Priority (docs/adr/0037): the list as the daily start page, its Today header, a quick filter, a calm fresh project.
  ['issues-priority', 'owner', '/p/shop/issues', ['Today', 'Urgent', 'users could not finish offer.submit (a critical flow)', 'Urgent and high'], 'normal'],
  ['issues-urgent-high', 'owner', '/p/shop/issues?important=true', ['Urgent and high', 'could not finish offer.submit'], 'filtered'],
  ['issues-priority-viewer', 'viewer', '/p/shop/issues', ['Today', 'could not finish offer.submit'], 'permission'],
  ['issues-empty', 'owner', '/p/empty/issues', ['No issues', 'No priorities yet'], 'empty'],
  ['issue-investigation', 'owner', '/p/shop/issues/5', 'What Argus found', 'normal'],
  ['issue-next-steps', 'owner', '/p/shop/issues/5', ['What to do next', 'Read what Argus found and how far the evidence goes', 'See the suspect change and who owns the code',
    'Hand it to a developer or a coding agent', 'Ask triage for a hypothesis', 'Record the fix attempt', 'What Argus checks after the fix ships'], 'normal'],
  ['issue-inferred-link', 'owner', '/p/shop/issues/3', 'Inferred', 'normal'],
  ['issue-suspect-commit', 'owner', '/p/shop/issues/4', 'Changed the failing line', 'normal'],
  ['issue-fix-verification', 'owner', '/p/shop/issues/6', 'Waiting for enough traffic', 'normal'],
  ['issue-no-sample-event', 'owner', '/p/shop/issues/7', 'Every occurrence of this issue has expired', 'missing'],
  ['issue-not-found', 'owner', '/p/shop/issues/9999', 'This issue was not found', 'error'],
  ['event-expired', 'owner', '/p/shop/events/0193b2c4-0000-7000-8000-000000000000', 'expired under retention', 'expired'],
  ['flows', 'owner', '/p/shop/flows', 'checkout', 'normal'],
  ['flow-checkout', 'owner', '/p/shop/flows/checkout', 'Runs that did not finish', 'normal'],
  ['flows-empty', 'owner', '/p/empty/flows', 'No flows yet', 'empty'],
  ['releases', 'owner', '/p/shop/releases', 'Are the fixes holding?', 'normal'],
  ['release-web-3.1.0', 'owner', '/p/shop/releases/r/web%403.1.0', 'New in this release', 'normal'],
  ['release-api-2.4.1', 'owner', '/p/shop/releases/r/api%402.4.1', 'Changes in this release', 'normal'],
  ['releases-empty', 'owner', '/p/empty/releases', 'No releases yet', 'empty'],
  ['intake', 'owner', '/p/shop/intake', 'Setup check', 'normal'],
  ['intake-empty', 'owner', '/p/empty/intake', 'Setup check', 'empty'],
  ['intake-viewer', 'viewer', '/p/shop/intake', 'Your role can see these settings but not change them', 'permission'],
  ['processing', 'owner', '/p/shop/processing', 'Alarms', 'normal'],
  ['processing-viewer', 'viewer', '/p/shop/processing', 'Only for project administrators', 'permission'],
  ['alerts', 'owner', '/p/shop/alerts', 'All rules', 'normal'],
  ['alerts-empty', 'owner', '/p/empty/alerts', 'No alert rules yet', 'empty'],
  ['alerts-viewer', 'viewer', '/p/shop/alerts', 'Your role is read-only', 'permission'],
  ['dependencies', 'owner', '/p/shop/dependencies', 'Dependencies', 'normal'],
  // Release monitoring check (docs/adr/0038): the release page, Data intake, and the empty project's calm state.
  ['release-monitoring-web-3.1.0', 'owner', '/p/shop/releases/r/web%403.1.0', 'Does Argus receive this release’s errors?', 'normal'],
  ['intake-monitoring', 'owner', '/p/shop/intake', 'Monitoring of live releases', 'normal'],
  ['intake-monitoring-empty', 'owner', '/p/empty/intake', 'No release is live right now', 'empty'],
  ['release-monitoring-viewer', 'viewer', '/p/shop/releases/r/web%403.1.0', 'Does Argus receive this release’s errors?', 'permission'],
  ['issues-bulk', 'owner', '/p/bulk/issues', 'JobFailedError', 'large'],
  ['releases-bulk', 'owner', '/p/bulk/releases', 'worker@1.', 'large'],
  ['project-not-found', 'owner', '/p/nope/issues', 'Project not found', 'error'],
];

for (const width of WIDTHS) {
  const sessions = { owner: await session('owner', width), viewer: await session('viewer', width) };
  for (const [name, user, path, expect, state] of SCREENS) {
    const { page, errors } = sessions[user];
    errors.length = 0;
    await page.goto(BASE + path);
    await settled(page);
    const has = await allShown(page, expect);
    const file = await shot(page, name, width);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    check(`${name} @${width}: shows ${JSON.stringify(expect)} (${state})`, has, file);
    check(`${name} @${width}: no page error`, errors.length === 0, errors.join('; '));
    check(`${name} @${width}: no horizontal page scroll`, overflow <= 1, `overflow ${overflow}px`);
  }

  // Large: the bulk project's issue list, paged with "Load more" (the list is cursor-paged, 25 a page).
  {
    const { page } = sessions.owner;
    await page.goto(`${BASE}/p/bulk/issues`);
    await settled(page);
    for (let i = 0; i < 4; i++) {
      await page.getByRole('button', { name: 'Load more' }).click();
      await page.waitForFunction((n) => document.querySelectorAll('.issue-title').length >= n, 25 * (i + 2), { timeout: 20_000 });
    }
    const rows = await page.locator('.issue-title').count();
    await shot(page, 'issues-bulk-paged', width);
    check(`issues-bulk-paged @${width}: 125 of 12000 issues after four pages, more on the server`, rows === 125 && (await shown(page, 'more on the server')), `${rows} rows`);
  }

  // Error: the server cannot be reached (every API call fails at the network level).
  {
    const { page } = sessions.owner;
    await page.route('**/api/v1/projects/**', (route) => route.abort('connectionrefused'));
    await page.goto(`${BASE}/p/shop/flows`);
    await settled(page);
    check(`server-unreachable @${width}: says the server could not be reached`, await shown(page, 'The server could not be reached'), await shot(page, 'server-unreachable', width));
    await page.unroute('**/api/v1/projects/**');
  }

  // Priority order: the first rows are the urgent ones, every assessed row says why it is there.
  {
    const { page } = sessions.owner;
    await page.goto(`${BASE}/p/shop/issues`);
    await settled(page);
    const order = await page.locator('.issue-list li[data-priority]').evaluateAll((rows) => rows.map((r) => r.getAttribute('data-priority')));
    const rank = { urgent: 3, high: 2, medium: 1, low: 0, none: -1 };
    const sorted = order.every((p, i) => i === 0 || rank[order[i - 1]] >= rank[p]);
    const why = await page.locator('.issue-list li[data-priority]:not([data-priority="none"]) .issue-why').count();
    const assessed = order.filter((p) => p !== 'none').length;
    check(`issues-priority-order @${width}: rows ordered urgent → low, each assessed row with its sentence`, order[0] === 'urgent' && sorted && why === assessed, order.join(','));
  }

  // Release monitoring check (docs/adr/0038): every screen says what the API says, per release and app.
  {
    const { page } = sessions.owner;
    const res = await page.request.get(`${BASE}/api/v1/projects/shop/monitoring`);
    const body = res.ok() ? await res.json() : null;
    const rows = body ? (body.data.releases ?? []).flatMap((r) => r.apps.map((a) => ({ ...a, release: a.release ?? r.release }))).concat(body.data.apps ?? []) : [];
    check(`monitoring-api @${width}: GET …/monitoring answers with evaluated apps`, res.ok() && rows.length > 0, `HTTP ${res.status()}, ${rows.map((r) => `${r.release} ${r.platform} ${r.state}`).join('; ')}`);
    const openParts = (apps) => apps.flatMap((a) => a.parts.filter((p) => p.status !== 'proven' && p.status !== 'not_applicable').map((p) => p.id)).sort();
    for (const rel of [...new Set(rows.map((r) => r.release))]) {
      const apps = rows.filter((r) => r.release === rel);
      await page.goto(`${BASE}/p/shop/releases/r/${encodeURIComponent(rel)}`);
      await settled(page);
      const states = await page.locator('.monitoring-app').evaluateAll((els) => els.map((e) => e.getAttribute('data-state')));
      const shownOpen = (await page.locator('.monitoring-app [data-part]').evaluateAll((els) => els.map((e) => e.getAttribute('data-part')))).sort();
      const fixes = await page.locator('.monitoring-app [data-part] .fix').count();
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      const file = await shot(page, `release-monitoring-${rel.replace(/[^a-z0-9.]+/gi, '-')}`, width);
      check(`release-monitoring ${rel} @${width}: one block per app in the API's state, every part not proven listed with what to do`,
        JSON.stringify(states) === JSON.stringify(apps.map((a) => a.state)) && JSON.stringify(shownOpen) === JSON.stringify(openParts(apps)) && fixes === shownOpen.length,
        `${file}: states ${states.join(',')}, not proven ${shownOpen.join(',') || 'none'}, ${fixes} fixes`);
      check(`release-monitoring ${rel} @${width}: no horizontal page scroll`, overflow <= 1, `overflow ${overflow}px`);
    }
    await page.goto(`${BASE}/p/shop/intake`);
    await settled(page);
    const listed = await page.locator('.monitoring-rows > li').count();
    check(`intake-monitoring @${width}: one row per live app, each linking to its release`, listed === rows.length && (await page.locator('.monitoring-rows > li a[href*="/releases/r/"]').count()) === rows.length, `${listed} rows`);
    const unproven = rows.filter((r) => (r.state === 'not_proven' || r.state === 'partly') && r.live_since);
    await page.goto(`${BASE}/p/shop/issues`);
    await settled(page);
    const line = await page.getByLabel('Release monitoring').count();
    check(`issues-monitoring-today @${width}: the admin's Today line is there exactly when a live app is not proven (${unproven.length} such apps)`, (line > 0) === (unproven.length > 0),
      await shot(page, 'issues-monitoring-today', width));
    const viewer = sessions.viewer.page;
    await viewer.goto(`${BASE}/p/shop/issues`);
    await settled(viewer);
    check(`issues-monitoring-viewer @${width}: a viewer's Today header has no monitoring line`, (await viewer.getByLabel('Release monitoring').count()) === 0, await shot(viewer, 'issues-monitoring-viewer', width));
    await page.goto(`${BASE}/p/shop/alerts`);
    await settled(page);
    const hasOption = (await page.locator('option[value="monitoring_unproven"]').count()) > 0;
    if (hasOption) await page.getByLabel('Trigger').selectOption('monitoring_unproven');
    check(`alerts-monitoring @${width}: the form offers "Monitoring of a release is not proven", explained, without a level filter`,
      hasOption && (await shown(page, 'Argus has not proven it receives its errors')) && (await page.getByLabel('Minimum level').count()) === 0, await shot(page, 'alerts-monitoring', width));
  }

  // Alert rule form: the priority filter and the "becomes urgent" trigger (not submitted).
  {
    const { page } = sessions.owner;
    await page.goto(`${BASE}/p/shop/alerts`);
    await settled(page);
    const trigger = page.getByLabel('Trigger');
    const hasOption = (await page.locator('option[value="priority"]').count()) > 0;
    if (hasOption) await trigger.selectOption('priority');
    const filter = page.getByLabel('Only for priority at least').first();
    const hasFilter = (await filter.count()) > 0;
    if (hasFilter) await filter.selectOption('high');
    check(`alerts-priority @${width}: the form offers "An issue becomes urgent" and "Only for priority at least"`, hasOption && hasFilter && (await shown(page, 'announced once per issue')),
      await shot(page, 'alerts-priority', width));
  }

  // Alert rule: edit form, then a test message and its delivery record.
  {
    const { page } = sessions.owner;
    await page.goto(`${BASE}/p/shop/alerts`);
    await settled(page);
    await page.getByRole('button', { name: 'Edit Regressions' }).click();
    await page.getByRole('region', { name: 'Edit Regressions' }).waitFor();
    await shot(page, 'alerts-edit', width);
    await page.getByRole('button', { name: 'Cancel' }).click();
    await page.getByRole('button', { name: 'Send a test message for Regressions' }).click();
    const msg = page.getByText(/Test message of Regressions queued|was sent less than a minute ago/);
    await msg.first().waitFor({ timeout: 10_000 });
    await page.waitForTimeout(3000);
    // A test less than a minute old (an earlier width) is refused by the server; the deliveries are opened by hand.
    if ((await page.getByRole('region', { name: 'Deliveries of Regressions' }).count()) === 0) await page.getByRole('button', { name: 'Deliveries of Regressions' }).click();
    await page.getByRole('region', { name: 'Deliveries of Regressions' }).getByRole('button', { name: 'Refresh' }).click();
    await settled(page);
    check(`alerts-test @${width}: the test message is in the deliveries`, await shown(page, 'test, no issue'), await shot(page, 'alerts-test', width));
  }

  for (const s of Object.values(sessions)) await s.context.close();
}

// Keyboard only: from the issue list into the investigation and through its sections, no mouse.
{
  const { context, page } = await session('owner', 1280);
  await page.goto(`${BASE}/p/shop/issues`);
  await settled(page);
  const focusName = () => page.evaluate(() => { const a = document.activeElement; return a ? `${a.tagName.toLowerCase()}:${(a.getAttribute('aria-label') ?? a.textContent ?? '').trim().slice(0, 60)}` : 'none'; });
  const steps = [];
  await page.keyboard.press('Tab');
  steps.push(await focusName());
  check('keyboard: the first Tab reaches "Skip to content"', steps[0].includes('Skip to content'), steps[0]);
  // Tab to the first issue title link.
  let found = false;
  for (let i = 0; i < 60 && !found; i++) {
    await page.keyboard.press('Tab');
    const f = await focusName();
    if (f.startsWith('a:ApiError') && (await page.evaluate(() => document.activeElement?.classList.contains('issue-title')))) found = true;
  }
  check('keyboard: Tab reaches the ApiError issue in the list', found, await focusName());
  await shot(page, 'keyboard-1-issue-list-focus', 1280, false);
  await page.keyboard.press('Enter');
  await page.waitForSelector('text=What Argus found');
  await settled(page);
  // Tab into the page: the jump links, then follow "How it happened".
  let jump = false;
  for (let i = 0; i < 80 && !jump; i++) {
    await page.keyboard.press('Tab');
    jump = (await focusName()).startsWith('a:How it happened');
  }
  check('keyboard: Tab reaches the "How it happened" jump link', jump, await focusName());
  await shot(page, 'keyboard-2-jump-link-focus', 1280, false);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(300);
  const hash = await page.evaluate(() => location.hash);
  check('keyboard: Enter on the jump link moves to the causal chain', hash === '#causal', hash);
  // Choose another occurrence of the chain with the keyboard.
  let occ = false;
  for (let i = 0; i < 40 && !occ; i++) {
    await page.keyboard.press('Tab');
    occ = (await focusName()).startsWith('button:Occurrence 2');
  }
  if (occ) await page.keyboard.press('Enter');
  check('keyboard: the occurrence switch is reachable and pressable', occ && (await page.locator('button[aria-pressed="true"]', { hasText: 'Occurrence 2' }).count()) === 1, await focusName());
  await shot(page, 'keyboard-3-occurrence-switch', 1280, false);
  const ring = await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle);
  check('keyboard: the focused control shows a focus ring', ring !== 'none', ring);
  await context.close();
}

await browser.close();
writeFileSync(join(OUT, 'checks.json'), `${JSON.stringify({ base: BASE, widths: WIDTHS, at: new Date().toISOString(), checks }, null, 1)}\n`);
const failed = checks.filter((c) => !c.ok);
console.log(`${checks.length - failed.length} of ${checks.length} checks passed`);
process.exit(failed.length ? 1 : 0);
