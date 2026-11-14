// Real-browser pass of the Noise and budget screens (docs/adr/0041) against a server started by server.sh and
// seeded by seed.py + seed_noise.py: the view compared with GET …/noise, every control set through the screen,
// checked through the API, then undone through the screen and checked again; a viewer's read-only states; the
// empty project; at 1280 and 390 px. Writes JPEGs (quality 80) and checks.json into OUT.
//
//   PLAYWRIGHT_DIR=<dir containing playwright/> node scripts/dashboard-check/noise.mjs http://127.0.0.1:57951 OUT KEYS.jsonl
//
// A check that fails is recorded as failed and the script exits 1; nothing is skipped silently.
import { createRequire } from 'node:module';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const require = createRequire(join(process.env.PLAYWRIGHT_DIR ?? '', 'playwright', 'index.js'));
const { chromium } = require('playwright');
const [, , BASE = 'http://127.0.0.1:57951', OUT = 'noise-shots', KEYS] = process.argv;
const PASSWORD = process.env.DC_PASSWORD ?? 'dashboard-check-pw';
const WIDTHS = [1280, 390];
mkdirSync(OUT, { recursive: true });
const keys = Object.fromEntries(readFileSync(KEYS, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)).map((k) => [k.project, k]));
const READ = keys.shop.read_key;

const checks = [];
function check(name, ok, detail = '') {
  checks.push({ name, ok: Boolean(ok), detail });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` — ${detail}` : ''}`);
}
/** The API as the read key sees it (never the session the screen uses). */
async function apiGet(path) {
  const res = await fetch(`${BASE}/api/v1/projects/shop/${path}`, { headers: { authorization: `Bearer ${READ}` } });
  return res.ok ? (await res.json()).data : { status: res.status };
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
async function settled(page) {
  await page.waitForLoadState('networkidle');
  await page.waitForFunction(() => document.querySelectorAll('.skeleton').length === 0, null, { timeout: 20_000 }).catch(() => {});
  await page.waitForTimeout(300);
}
async function shot(page, name, width) {
  const file = `${name}-${width}.jpg`;
  await page.screenshot({ path: join(OUT, file), fullPage: true, type: 'jpeg', quality: 80 });
  return file;
}
const overflow = (page) => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
async function layout(page, name, width, errors) {
  const o = await overflow(page);
  check(`${name} @${width}: no horizontal page scroll`, o <= 1, `overflow ${o}px`);
  check(`${name} @${width}: no page error`, errors.length === 0, errors.join('; '));
  errors.length = 0;
}
/** Polls the API until `ok(value)`; the screen's write and the API read are separate requests. */
async function until(path, ok, timeout = 10_000) {
  const end = Date.now() + timeout;
  let v;
  do {
    v = await apiGet(path);
    if (ok(v)) return { ok: true, v };
    await new Promise((r) => setTimeout(r, 250));
  } while (Date.now() < end);
  return { ok: false, v };
}

const first = await apiGet('noise?days=7');
const noisy = first.noisiest_issues?.[0];
check('noise-api: GET …/noise answers with the noisy issue first', noisy && /PriceWidgetError/.test(noisy.title), noisy ? `#${noisy.short_id} ${noisy.events} events, ${noisy.people} people, ${Math.round(noisy.share * 100)} %` : JSON.stringify(first));
check('noise-api: it suggests sampling the noisy issue and raising the ignored rule', ['sample_noisy_issue', 'raise_rule_min_priority'].every((k) => first.suggestions?.some((s) => s.kind === k)),
  (first.suggestions ?? []).map((s) => `${s.kind}: ${s.text}`).join(' | '));
const rules = (await apiGet('alert-rules')) ?? [];
// The digest is set on the other rule: a change of the hook rule would (rightly) end its suggestions, which the 390 px pass applies.
const hook = rules.find((r) => r.name === 'Regressions');

for (const width of WIDTHS) {
  const owner = await session('owner', width);
  const viewer = await session('viewer', width);
  const { page, errors } = owner;

  // ---- a viewer first, while every suggestion is still open ----------------------------------------
  {
    const v = viewer.page;
    await v.goto(`${BASE}/p/shop/noise`);
    await settled(v);
    check(`noise-viewer @${width}: a viewer reads the view, cannot apply`, (await v.getByRole('button', { name: 'Apply' }).count()) === 0 && (await v.getByText(/Only a project administrator can apply it/).count()) > 0);
    check(`noise-viewer @${width}: a viewer sees the budget read-only`, (await v.getByText('Your role can see the budget but not change it.').count()) === 1);
    await shot(v, 'noise-viewer', width);
    await layout(v, 'noise-viewer', width, viewer.errors);
    await v.goto(`${BASE}/p/shop/issues/${noisy.short_id}`);
    await settled(v);
    check(`issue-noise-viewer @${width}: a viewer sees the controls read-only`, (await v.getByText('Your role can see this setting but not change it.').count()) === 2 && (await v.getByRole('button', { name: 'Mute alerts…' }).count()) === 0);
  }

  // ---- the view, compared with the API -----------------------------------------------------------
  {
    const view = await apiGet('noise?days=7');
    await page.goto(`${BASE}/p/shop/noise`);
    await settled(page);
    const ids = await page.locator('[data-suggestion]').evaluateAll((els) => els.map((e) => e.getAttribute('data-suggestion')));
    check(`noise-view @${width}: one row per suggestion of the API, in its order, each with Apply`,
      JSON.stringify(ids) === JSON.stringify(view.suggestions.map((s) => s.id)) && (await page.getByRole('button', { name: 'Apply' }).count()) === ids.length, ids.join(', '));
    const firstRow = await page.locator('.noise-issues tbody tr').first().getAttribute('data-issue');
    check(`noise-view @${width}: the noisiest issue is the API's first`, firstRow === String(view.noisiest_issues[0].short_id), `#${firstRow}`);
    const totals = await page.getByTestId('alert-totals').textContent();
    const t = view.alerts.totals;
    check(`noise-view @${width}: alert totals as the API counts them`, totals.includes(`${t.alerts.toLocaleString('en-US')} alert`) && totals.includes(`${t.acted_on.toLocaleString('en-US')} acted on`) && totals.includes(`${t.ignored.toLocaleString('en-US')} ignored`), totals);
    const days = await page.locator('.noise-events svg[role="img"] rect.bar').count();
    // The API lists the days with events; the chart shows every UTC date the window touches, a day without events as zero.
    const dates = [];
    for (let t = Date.parse(view.window.from.slice(0, 10)); t <= Date.parse(view.window.to); t += 86_400_000) dates.push(new Date(t).toISOString().slice(0, 10));
    check(`noise-view @${width}: one column per UTC date of the window, every day the API lists among them`,
      days === dates.length && view.events.per_day.every((d) => dates.includes(d.day)), `${days} columns for ${dates[0]}..${dates.at(-1)}; API days ${view.events.per_day.map((d) => `${d.day} ${d.events}`).join(', ')}`);
    const left = await page.locator('.noise-drops [data-stage]').count();
    check(`noise-view @${width}: what was left out, in five places`, left === 5, `${left} rows`);
    await shot(page, 'noise-view', width);
    await layout(page, 'noise-view', width, errors);
  }

  // ---- a suggestion applied and undone (sampling at 1280, the rule's priority at 390) ----------------
  {
    const kind = width === 1280 ? 'sample_noisy_issue' : 'raise_rule_min_priority';
    const view = await apiGet('noise?days=7');
    const s = view.suggestions.find((x) => x.kind === kind);
    if (!s) {
      check(`suggestion ${kind} @${width}: listed`, false, view.suggestions.map((x) => x.kind).join(', '));
    } else {
      const row = page.locator(`[data-suggestion="${s.id}"]`);
      await row.getByRole('button', { name: 'Apply' }).click();
      await row.getByText(/^Applied\./).waitFor({ timeout: 10_000 });
      const applied = kind === 'sample_noisy_issue'
        ? await until(`issues/${s.target.id}/sampling`, (v) => v.sampling?.keep_per_hour === s.action.body.keep_per_hour)
        : await until('alert-rules', (v) => Array.isArray(v) && v.find((r) => r.id === s.target.id)?.min_priority === s.action.body.min_priority);
      check(`suggestion ${kind} @${width}: Apply made exactly the change it names`, applied.ok, s.text);
      await shot(page, `noise-suggestion-applied`, width);
      await row.getByRole('button', { name: 'Undo' }).click();
      await row.getByText('Undone: back to how it was.').waitFor({ timeout: 10_000 });
      const undone = kind === 'sample_noisy_issue'
        ? await until(`issues/${s.target.id}/sampling`, (v) => v.sampling === null)
        : await until('alert-rules', (v) => Array.isArray(v) && (v.find((r) => r.id === s.target.id)?.min_priority ?? null) === null);
      check(`suggestion ${kind} @${width}: Undo restored the value before`, undone.ok);
      await layout(page, 'noise-suggestion', width, errors);
    }
  }

  // ---- issue page: mute and sampling --------------------------------------------------------------
  {
    await page.goto(`${BASE}/p/shop/issues/${noisy.short_id}`);
    await settled(page);
    const mute = page.locator('[data-control="mute"]');
    await mute.getByRole('button', { name: 'Mute alerts…' }).click();
    await mute.getByLabel('How long').selectOption('7d');
    await mute.getByLabel('Why (optional)').fill('Known widget bug, fix next week');
    await mute.getByRole('button', { name: 'Mute alerts', exact: true }).click();
    await mute.getByText(/^Muted\. Before: Not muted/).waitFor({ timeout: 10_000 });
    const muted = await until(`issues/${noisy.issue_id}/mute`, (v) => v.muted === true && v.mute?.until_regression === true && v.mute?.reason === 'Known widget bug, fix next week');
    check(`issue-mute @${width}: muting through the screen is what the API stores`, muted.ok, muted.v.mute?.lifts_when ?? JSON.stringify(muted.v));
    await mute.getByText(/Alerts for this issue are paused until the first of/).waitFor();
    const samp = page.locator('[data-control="sampling"]');
    await samp.getByLabel('Keep whole, per hour').fill('20');
    await samp.getByRole('button', { name: /Start sampling|Save/ }).click();
    await samp.getByText(/Saved: the first 20 events of each hour are kept whole/).waitFor({ timeout: 10_000 });
    const sampled = await until(`issues/${noisy.issue_id}/sampling`, (v) => v.sampling?.keep_per_hour === 20);
    check(`issue-sampling @${width}: sampling through the screen is what the API stores`, sampled.ok);
    check(`issue-noise @${width}: the page says people counts stay exact`, (await page.getByText(/People counts stay exact/).count()) === 1);
    await shot(page, 'issue-noise-controls', width);

    // The issue list: the muted issue leaves the default list and is one choice away.
    await page.goto(`${BASE}/p/shop/issues`);
    await settled(page);
    const inDefault = await page.locator('.issue-title', { hasText: 'PriceWidgetError' }).count();
    const hidden = await page.getByTestId('muted-hidden').textContent().catch(() => '');
    await page.getByLabel('Muted issues').selectOption('only');
    await settled(page);
    const onlyMuted = await page.locator('.issue-list .issue-title').allTextContents();
    check(`issues-muted @${width}: the muted issue is out of the default list, counted, and alone under "Only muted"`,
      inDefault === 0 && /1 hidden/.test(hidden ?? '') && onlyMuted.length === 1 && /PriceWidgetError/.test(onlyMuted[0]), `${hidden}; only: ${onlyMuted.join(' | ')}`);
    await shot(page, 'issues-muted-only', width);
    await layout(page, 'issues-muted', width, errors);

    // Undo both through the screen (the history lists them).
    await page.goto(`${BASE}/p/shop/issues/${noisy.short_id}`);
    await settled(page);
    await page.locator('[data-control="mute"]').getByRole('button', { name: 'Unmute' }).click();
    await page.locator('[data-control="mute"]').getByText(/Unmuted: alerts are sent again\. Before: Muted until/).waitFor({ timeout: 10_000 });
    check(`issue-mute @${width}: Unmute through the screen`, (await until(`issues/${noisy.issue_id}/mute`, (v) => v.muted === false)).ok);
    await page.locator('[data-control="sampling"]').getByRole('button', { name: 'Keep every event' }).click();
    await page.locator('[data-control="sampling"]').getByText(/Sampling off/).waitFor({ timeout: 10_000 });
    await page.locator('[data-control="sampling"]').getByRole('button', { name: 'Undo' }).click();
    await page.locator('[data-control="sampling"]').getByText(/^Undone/).waitFor({ timeout: 10_000 });
    check(`issue-sampling @${width}: Undo of "keep every event" puts 20 an hour back`, (await until(`issues/${noisy.issue_id}/sampling`, (v) => v.sampling?.keep_per_hour === 20)).ok);
    await page.locator('[data-control="sampling"]').getByRole('button', { name: 'Keep every event' }).click();
    await page.locator('[data-control="sampling"]').getByText(/Sampling off/).waitFor({ timeout: 10_000 });
    const history = await page.locator('[data-control="mute"] .noise-history li').count();
    check(`issue-mute @${width}: the history lists the changes`, history >= 2, `${history} rows`);
    await layout(page, 'issue-noise', width, errors);
  }

  // ---- alert rule: digest through the screen, then Undo -------------------------------------------
  {
    await page.goto(`${BASE}/p/shop/alerts`);
    await settled(page);
    await page.getByRole('button', { name: `When ${hook.name} sends` }).click();
    const editor = page.getByRole('region', { name: `When ${hook.name} sends` });
    await editor.getByLabel('Collect alerts').selectOption('60');
    await editor.getByLabel('Quiet hours: send nothing at night').check();
    await editor.getByLabel('Time zone').fill('Europe/Istanbul');
    await editor.getByRole('button', { name: 'Save' }).click();
    await editor.getByText(/^Saved: Collected into one message every hour\./).waitFor({ timeout: 10_000 });
    const set = await until(`alert-rules/${hook.id}/delivery`, (v) => v.delivery?.digest_minutes === 60 && v.delivery?.quiet_hours?.timezone === 'Europe/Istanbul');
    check(`alerts-delivery @${width}: digest and quiet hours through the screen are what the API stores`, set.ok, JSON.stringify(set.v.delivery));
    await shot(page, 'alerts-delivery', width);
    await editor.getByRole('button', { name: 'Undo' }).click();
    await editor.getByText(/^Undone/).waitFor({ timeout: 10_000 });
    check(`alerts-delivery @${width}: Undo sends at once again`, (await until(`alert-rules/${hook.id}/delivery`, (v) => v.delivery && v.delivery.digest_minutes === null && v.delivery.quiet_hours === null)).ok);
    await layout(page, 'alerts-delivery', width, errors);
  }

  // ---- event budget and triage settings on the page, then Undo ------------------------------------
  {
    await page.goto(`${BASE}/p/shop/noise#limits`);
    await settled(page);
    const budget = page.locator('[data-control="budget"]');
    await budget.getByLabel('Period').selectOption('day');
    await budget.getByLabel('At most, events').fill('100000');
    await budget.getByRole('button', { name: /Set the budget|Save/ }).click();
    await budget.getByText(/^Saved: At most 100,000 events a day\./).waitFor({ timeout: 10_000 });
    check(`noise-budget @${width}: the budget through the screen is what the API stores`, (await until('settings/event-budget', (v) => v.budget?.max_events === 100000 && v.budget?.period === 'day')).ok);
    await page.reload();
    await settled(page);
    const kept = await page.locator('[data-control="budget"] .noise-classes li[data-kept="always"]').count();
    check(`noise-budget @${width}: the page says what is always kept`, kept >= 3, `${kept} classes always kept`);
    await shot(page, 'noise-budget', width);
    await page.locator('[data-control="budget"]').getByRole('button', { name: 'Turn the budget off' }).click();
    await page.locator('[data-control="budget"]').getByText(/The event budget is off\. Before: At most 100,000 events a day\./).waitFor({ timeout: 10_000 });
    check(`noise-budget @${width}: turned off again`, (await until('settings/event-budget', (v) => v.budget === null)).ok);

    const triage = page.locator('[data-control="triage"]');
    const models = await triage.getByLabel('Model').locator('option').allTextContents();
    const priced = (await apiGet('settings/triage')).priced_models ?? [];
    check(`noise-triage @${width}: the model list is exactly the server's priced models`, JSON.stringify(models) === JSON.stringify(priced), models.join(', '));
    await triage.getByLabel('Model').selectOption('claude-opus-5-5');
    await triage.getByLabel('Monthly cap (US dollars)').fill('150');
    await triage.getByRole('button', { name: 'Save' }).click();
    await triage.getByText(/^Saved: Off, model claude-opus-5-5, at most \$150 a month\./).waitFor({ timeout: 10_000 });
    check(`noise-triage @${width}: model and cap through the screen are what the API stores`, (await until('settings/triage', (v) => v.settings?.model === 'claude-opus-5-5' && v.settings?.monthly_budget_usd_cents === 15000)).ok);
    check(`noise-triage @${width}: the one automatic run per issue is explained`, /at most once per issue/.test(await page.getByTestId('triage-once').textContent()));
    await shot(page, 'noise-triage', width);
    await triage.getByRole('button', { name: 'Undo' }).click();
    await triage.getByText(/^Undone/).waitFor({ timeout: 10_000 });
    const back = await until('settings/triage', (v) => v.settings && v.settings.monthly_budget_usd_cents === 0);
    check(`noise-triage @${width}: Undo restored the settings before`, back.ok, JSON.stringify(back.v.settings));
    await page.reload();
    await settled(page);
    const changes = await page.locator('.noise-history li[data-control]').count();
    check(`noise-history @${width}: recent changes list the controls just used`, changes >= 4, `${changes} rows`);
    await shot(page, 'noise-history', width);
    await layout(page, 'noise-limits', width, errors);
  }

  // ---- the empty project ---------------------------------------------------------------------------
  {
    await page.goto(`${BASE}/p/empty/noise`);
    await settled(page);
    check(`noise-empty @${width}: the empty project is calm`, (await page.getByText('No events in this window').count()) === 1 && (await page.getByText(/No suggestion right now/).count()) === 1);
    await shot(page, 'noise-empty', width);
    await layout(page, 'noise-empty', width, errors);
  }

  await owner.context.close();
  await viewer.context.close();
}

await browser.close();
writeFileSync(join(OUT, 'checks.json'), `${JSON.stringify({ base: BASE, widths: WIDTHS, at: new Date().toISOString(), checks }, null, 1)}\n`);
const failed = checks.filter((c) => !c.ok);
console.log(`${checks.length - failed.length} of ${checks.length} checks passed`);
process.exit(failed.length ? 1 : 0);
