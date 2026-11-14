// The "Noise and budget" page (docs/adr/0041, docs/protocol/noise-view-v1.md): each section against the mock
// view (events per day against the daily budget, what was left out and where, storage, triage cost, alerts per
// rule acted on or ignored, the noisiest issues and rules, recent changes), every suggestion's Apply and Undo
// (the control's own undo first, the suggestion's when the control answers none), "Not now" and its undo, a
// viewer, the window switch, and the empty / loading / error / older-server states.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { ISSUES, RULE } from '../mock/fixtures';
import { mockFetch, mockState, resetMock } from '../mock/handler';
import { NOISY_ISSUE, noiseMock } from '../mock/noise';
import recordedRaw from '../mock/recorded/noise.json?raw';

function open(path = '/p/atlas/noise') {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
interface Call { method: string; path: string; query: string; body: unknown }
function record(): Call[] {
  const calls: Call[] = [];
  setTransport(async (input, init) => {
    const u = new URL(input, 'http://argus.mock');
    calls.push({ method: (init?.method ?? 'GET').toUpperCase(), path: u.pathname.replace(/^\/api\/v1/, ''), query: u.search, body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined });
    return mockFetch(input, init);
  });
  return calls;
}
const writes = (calls: Call[]) => calls.filter((c) => c.method !== 'GET');
const region = (name: string | RegExp) => screen.findByRole('region', { name });
const idOf = (shortId: number) => ISSUES.find((i) => i.short_id === shortId)!.id;
const suggestion = async (id: string) => {
  const panel = await region(/Suggestions/);
  await waitFor(() => expect(panel.querySelector(`[data-suggestion="${id}"]`)).toBeTruthy());
  return panel.querySelector(`[data-suggestion="${id}"]`) as HTMLElement;
};

describe('noise and budget page: sections', () => {
  it('shows events per day against the daily budget, and by kind, app and release', async () => {
    open();
    const ev = await region(/Events stored/);
    const chart = within(ev).getByRole('img', { name: /^Events stored per day: [\d,]+ events in 8 days, daily budget 50,000 a day, over it on 0 days/ });
    expect(chart.querySelectorAll('rect.bar')).toHaveLength(8); // the 7 days back from now touch 8 UTC dates
    expect(chart.querySelector('line.limit')).toBeTruthy();
    expect(within(ev).getByText('Limits per minute: 500 errors, 20,000 other events.')).toBeTruthy();
    const byKind = within(ev).getByText('By kind').parentElement!;
    expect([...byKind.querySelectorAll('li')].map((li) => li.querySelector('span')!.textContent)).toEqual(['Network requests', 'Errors', 'Page and screen changes', 'Sessions', 'Server spans']);
    const byApp = within(ev).getByText('By app').parentElement!;
    expect(byApp.textContent).toMatch(/Web.*iOS.*Android.*Node/);
    expect(within(ev).getByText('By release').parentElement!.textContent).toMatch(/web@2\.14\.0.*more events from other releases/);
    fireEvent.keyDown(chart, { key: 'ArrowLeft' }); // the newest day
    expect(within(ev).getByText(/events on/).closest('figcaption')!.textContent).toMatch(/network requests [\d,]+/);
  });

  it('says what was left out and where, apart from what was stored thinned', async () => {
    open();
    const d = await region(/Left out or thinned/);
    const rows = Object.fromEntries([...d.querySelectorAll('[data-stage]')].map((li) => [li.getAttribute('data-stage'), li.textContent]));
    expect(rows.sdk).toMatch(/Left out in the app by the SDK412the app’s queue was full 344, sent too fast 68/);
    expect(rows.ingest).toMatch(/2,328.*left out by sampling 2,170.*over a limit per minute 140.*not valid 18/);
    expect(rows.budget).toMatch(/event budget830network requests 581, page and screen changes 249/);
    expect(rows.flood).toMatch(/flood protection\)30in 1 hour/);
    expect(rows.sampling).toMatch(/issue sampling\)1,320counted with time, release and person/);
    expect(within(d).getByText(/a sampled event keeps its time, release and person, so counts and people stay exact/)).toBeTruthy();
    expect(within(d).getByRole('link', { name: /#412 TypeError/ }).getAttribute('href')).toBe('/p/atlas/issues/412');
  });

  it('shows storage against its limits and triage spend, pace and runs', async () => {
    open();
    const s = await region(/^Storage/);
    expect(s.textContent).toMatch(/Database size.*shared by every project/);
    expect(within(s).getByRole('img', { name: /Build file storage against its quota: .*\(91/ })).toBeTruthy();
    const t = await region(/^Triage cost/);
    expect(within(t).getByText('$42.12').closest('p')!.textContent).toMatch(/spent of \$150 this month/);
    expect(within(t).getByTestId('triage-pace').textContent).toMatch(/At this pace the month ends near \$87\.75/);
    expect(within(t).getByTestId('triage-runs-window').textContent).toBe('In 7 days: 9 automatic runs (at most one per issue) and 3 manual re-runs.');
  });

  it('shows alerts per rule per day, acted on against ignored, and the noisiest rules', async () => {
    open();
    const a = await region(/Alerts per rule/);
    expect(within(a).getByTestId('alert-totals').textContent).toBe('74 alerts in 7 days: 7 acted on, 62 ignored, 5 too recent to judge.');
    const hook = a.querySelector(`[data-rule="${RULE.webhook}"]`) as HTMLElement;
    expect(within(hook).getByText('37 alerts, 0 % acted on')).toBeTruthy();
    expect(within(hook).getByRole('img', { name: /^Alerts of New issues to the on-call hook per day: \d+ alerts in 8 days/ })).toBeTruthy();
    expect(within(hook).getByRole('img', { name: 'Alerts of New issues to the on-call hook: Ignored 35, Too recent to judge 2' })).toBeTruthy();
    const off = a.querySelector(`[data-rule="${RULE.disabled}"]`) as HTMLElement;
    expect(within(off).getByText('No alert in this window.')).toBeTruthy();
    expect(within(off).getByText('Off')).toBeTruthy();
    const rules = await region(/Noisiest alert rules/);
    expect(rules.textContent).toMatch(/New issues to the on-call hook37 alerts, 35 ignored, 0 % acted on/);
  });

  it('lists the noisiest issues with their share, people, alerts and controls', async () => {
    open();
    const t = await region(/Noisiest issues/);
    const first = t.querySelector('[data-issue="412"]') as HTMLElement;
    expect([...first.querySelectorAll('td.num')].map((c) => c.textContent)).toEqual(['3,904', '41 %', '2', '1']);
    expect(within(first).getByText('First 50 an hour kept')).toBeTruthy();
    expect(within(first).getByRole('link').getAttribute('href')).toBe('/p/atlas/issues/412');
  });

  it('lists the recent changes of every control, and the triage history in its panel', async () => {
    noiseMock.triage.history = [{ at: new Date(Date.now() - 3_600_000).toISOString(), actor: 'user:deniz@atlas.example', cause: 'user', previous: null,
      value: { enabled: true, monthly_budget_usd_cents: 15_000, max_rounds: 3, min_level: 'error', triggers: ['new_issue'], model: 'claude-opus-5-5' }, note: null }];
    open();
    const r = await region(/Recent changes/);
    const rows = [...r.querySelectorAll('li[data-control]')];
    expect(rows.map((li) => li.getAttribute('data-control'))).toEqual(['triage', 'issue_sampling', 'issue_sampling', 'rule_delivery', 'event_budget']);
    expect(rows[0]!.textContent).toMatch(/Triage · deniz@atlas\.example: On, model claude-opus-5-5, at most \$150 a month\.Before: Triage off/);
    const triage = await region(/^Triage$/);
    expect(within(triage).getByText('History of changes').closest('details')!.querySelectorAll('li')).toHaveLength(1);
  });
});

describe('noise and budget page: suggestions', () => {
  it('lists every suggestion as a sentence with Apply and Not now', async () => {
    open();
    const panel = await region(/Suggestions/);
    await waitFor(() => expect(panel.querySelectorAll('[data-suggestion]')).toHaveLength(5));
    expect(within(panel).getAllByRole('button', { name: 'Apply' })).toHaveLength(5);
    expect(panel.textContent).toMatch(/Rule “New issues to the on-call hook” fired 37 times in 7 days and none was acted on: send only issues of high priority or above\./);
  });

  it('applies the sampling suggestion and undoes it with the control’s own undo', async () => {
    const calls = record();
    open();
    const row = await suggestion(`lower_issue_sampling:${idOf(NOISY_ISSUE)}`);
    fireEvent.click(within(row).getByRole('button', { name: 'Apply' }));
    await within(row).findByText(/Applied\. Undo keeps 50 an hour again/);
    expect(writes(calls)[0]).toMatchObject({ method: 'PUT', path: `/projects/atlas/issues/${idOf(NOISY_ISSUE)}/sampling`, body: { keep_per_hour: 5 } });
    expect(noiseMock.sampling.get(idOf(NOISY_ISSUE))!.value!.keep_per_hour).toBe(5);
    // The view reloads; the applied suggestion stays on screen with its Undo although the server no longer lists it.
    await waitFor(() => expect(calls.filter((c) => c.path === '/projects/atlas/noise').length).toBe(2));
    fireEvent.click(within(await suggestion(`lower_issue_sampling:${idOf(NOISY_ISSUE)}`)).getByRole('button', { name: 'Undo' }));
    await screen.findByText('Undone: back to how it was.');
    expect(writes(calls)[1]).toMatchObject({ method: 'PUT', path: `/projects/atlas/issues/${idOf(NOISY_ISSUE)}/sampling`, body: { keep_per_hour: 50 } });
    expect(noiseMock.sampling.get(idOf(NOISY_ISSUE))!.value!.keep_per_hour).toBe(50);
  });

  it('applies the mute suggestion, and Undo unmutes', async () => {
    const calls = record();
    open();
    const row = await suggestion(`mute_ignored_issue:${idOf(391)}`);
    fireEvent.click(within(row).getByRole('button', { name: 'Apply' }));
    await within(row).findByText(/Applied\. Undo sends its alerts again/);
    expect(writes(calls)[0]!.body).toMatchObject({ until_regression: true, until_more_people: 5 });
    expect(noiseMock.mutes.get(idOf(391))!.value).toBeTruthy();
    fireEvent.click(within(await suggestion(`mute_ignored_issue:${idOf(391)}`)).getByRole('button', { name: 'Undo' }));
    await screen.findByText('Undone: back to how it was.');
    expect(writes(calls)[1]).toMatchObject({ method: 'DELETE', path: `/projects/atlas/issues/${idOf(391)}/mute` });
    expect(noiseMock.mutes.get(idOf(391))!.value).toBeNull();
  });

  it('applies the rule priority suggestion (a PATCH that answers no undo) and undoes it with the suggestion’s undo', async () => {
    const calls = record();
    open();
    const row = await suggestion(`raise_rule_min_priority:${RULE.webhook}`);
    fireEvent.click(within(row).getByRole('button', { name: 'Apply' }));
    await within(row).findByText(/Applied\./);
    expect(writes(calls)[0]).toMatchObject({ method: 'PATCH', path: `/projects/atlas/alert-rules/${RULE.webhook}`, body: { min_priority: 'high' } });
    expect(mockState.alertRules.find((r) => r.id === RULE.webhook)!.min_priority).toBe('high');
    fireEvent.click(within(await suggestion(`raise_rule_min_priority:${RULE.webhook}`)).getByRole('button', { name: 'Undo' }));
    await screen.findByText('Undone: back to how it was.');
    expect(writes(calls)[1]).toMatchObject({ method: 'PATCH', body: { min_priority: null } });
    expect(mockState.alertRules.find((r) => r.id === RULE.webhook)!.min_priority).toBeNull();
  });

  it('applies the digest and the budget suggestions, each undone in one call', async () => {
    const calls = record();
    open();
    fireEvent.click(within(await suggestion(`digest_busy_rule:${RULE.email}`)).getByRole('button', { name: 'Apply' }));
    await within(await suggestion(`digest_busy_rule:${RULE.email}`)).findByText(/Applied\./);
    expect(noiseMock.delivery.get(RULE.email)!.value.digest_minutes).toBe(60);
    fireEvent.click(within(await suggestion(`digest_busy_rule:${RULE.email}`)).getByRole('button', { name: 'Undo' }));
    await within(await suggestion(`digest_busy_rule:${RULE.email}`)).findByText('Undone: back to how it was.');
    expect(noiseMock.delivery.get(RULE.email)!.value.digest_minutes).toBeNull();

    fireEvent.click(within(await suggestion('raise_event_budget:project')).getByRole('button', { name: 'Apply' }));
    await within(await suggestion('raise_event_budget:project')).findByText(/Applied\./);
    expect(noiseMock.budget.value!.max_events).toBe(75_000);
    // The budget panel below follows.
    const budget = await region(/^Event budget/);
    await within(budget).findByText('At most 75,000 events a day.');
    fireEvent.click(within(await suggestion('raise_event_budget:project')).getByRole('button', { name: 'Undo' }));
    await within(await suggestion('raise_event_budget:project')).findByText('Undone: back to how it was.');
    expect(noiseMock.budget.value!.max_events).toBe(50_000);
    expect(writes(calls).map((c) => `${c.method} ${c.path.replace('/projects/atlas/', '')}`)).toEqual([
      `PUT alert-rules/${RULE.email}/delivery`, `PUT alert-rules/${RULE.email}/delivery`, 'PUT settings/event-budget', 'PUT settings/event-budget',
    ]);
  });

  it('hides a suggestion with Not now, and its Undo brings it back', async () => {
    const calls = record();
    open();
    const id = `digest_busy_rule:${RULE.email}`;
    fireEvent.click(within(await suggestion(id)).getByRole('button', { name: 'Not now' }));
    await within(await suggestion(id)).findByText(/Hidden\. It comes back only with new evidence/);
    expect(writes(calls)[0]).toMatchObject({ method: 'POST', path: `/projects/atlas/noise/suggestions/${encodeURIComponent(id).replace(/%3A/g, ':')}/dismiss` });
    expect(noiseMock.dismissed.has(id)).toBe(true);
    fireEvent.click(within(await suggestion(id)).getByRole('button', { name: 'Undo' }));
    await within(await suggestion(id)).findByText('Undone: back to how it was.');
    expect(writes(calls)[1]!.method).toBe('DELETE');
    expect(noiseMock.dismissed.has(id)).toBe(false);
  });

  it('shows a refused apply in plain words and keeps Apply', async () => {
    noiseMock.writeError = { status: 400, code: 'invalid_sampling', message: 'keep_per_hour must be 1..=100000' };
    open();
    const row = await suggestion(`lower_issue_sampling:${idOf(NOISY_ISSUE)}`);
    fireEvent.click(within(row).getByRole('button', { name: 'Apply' }));
    expect((await within(row).findByRole('alert')).textContent).toBe('Applying failed: keep_per_hour must be 1..=100000');
    expect(within(row).getByRole('button', { name: 'Apply' })).toBeTruthy();
  });

  it('a viewer reads the suggestions but cannot apply them', async () => {
    resetMock({ canWrite: false });
    open();
    const panel = await region(/Suggestions/);
    await waitFor(() => expect(panel.querySelectorAll('[data-suggestion]')).toHaveLength(5));
    expect(within(panel).queryByRole('button', { name: 'Apply' })).toBeNull();
    expect(within(panel).getAllByText(/Only a project administrator can apply it\./)).toHaveLength(5);
  });

  it('says so calmly when there is nothing to suggest', async () => {
    noiseMock.budget.value = { period: 'day', max_events: 90_000 };
    noiseMock.sampling.get(idOf(NOISY_ISSUE))!.value!.keep_per_hour = 5;
    noiseMock.mutes.set(idOf(391), { value: { until: null, until_regression: true, until_more_people: null, reason: null, people_at_mute: 1, muted_by: null, muted_at: new Date().toISOString(), lifts_when: '' }, history: [] });
    noiseMock.delivery.set(RULE.email, { value: { digest_minutes: 60, quiet_hours: null }, held: 0, history: [] });
    mockState.alertRules.find((r) => r.id === RULE.webhook)!.min_priority = 'high';
    open();
    const panel = await region(/Suggestions/);
    await within(panel).findByText(/No suggestion right now: no issue, rule or limit stands out in the last 7 days\./);
  });
});

describe('noise and budget page: recorded answers of the real server', () => {
  // scripts/dashboard-check/record.py --noise-only, after seed.py + seed_noise.py (one issue with 300 events from
  // two people, a rule that fired 31 times and was never acted on).
  const recorded = JSON.parse(recordedRaw) as Record<string, { data: unknown }>;
  function serveRecorded() {
    setTransport(async (input, init) => {
      const path = new URL(input, 'http://argus.mock').pathname.replace(/^\/api\/v1\/projects\/atlas/, '');
      const answer = path === '/noise' ? recorded.noise : path === '/settings/event-budget' ? recorded.event_budget : path === '/settings/triage' ? recorded.triage_settings : null;
      if (answer && (init?.method ?? 'GET') === 'GET') return new Response(JSON.stringify(answer), { status: 200, headers: { 'Content-Type': 'application/json' } });
      return mockFetch(input, init);
    });
  }

  it('renders the real view: its suggestions in order, the noisy issue first, the ignored rule', async () => {
    serveRecorded();
    open();
    const view = recorded.noise!.data as { suggestions: Array<{ id: string; text: string }>; noisiest_issues: Array<{ short_id: number }>; alerts: { totals: { alerts: number; ignored: number } } };
    const panel = await region(/Suggestions/);
    await waitFor(() => expect([...panel.querySelectorAll('[data-suggestion]')].map((e) => e.getAttribute('data-suggestion'))).toEqual(view.suggestions.map((s) => s.id)));
    for (const s of view.suggestions) expect(panel.textContent).toContain(s.text);
    const issues = await region(/Noisiest issues/);
    expect(issues.querySelector('tbody tr')!.getAttribute('data-issue')).toBe(String(view.noisiest_issues[0]!.short_id));
    expect(screen.getByTestId('alert-totals').textContent).toContain(`${view.alerts.totals.ignored} ignored`);
    await screen.findByText(/No event budget: Argus stores everything/);
  });
});

describe('noise and budget page: window and states', () => {
  it('switches to 30 days', async () => {
    const calls = record();
    open();
    await region(/Events stored/);
    fireEvent.change(screen.getByLabelText('Window'), { target: { value: '30' } });
    await waitFor(() => expect(calls.some((c) => c.path === '/projects/atlas/noise' && c.query === '?days=30')).toBe(true));
    const ev = await region(/Events stored/);
    await waitFor(() => expect(within(ev).getByRole('img', { name: /in 31 days/ }).querySelectorAll('rect.bar')).toHaveLength(31));
  });

  it('shows calm empty states for a project without data, and the limits still work', async () => {
    open('/p/atlas-backoffice/noise');
    await screen.findByText('No events in this window');
    expect(screen.getByText(/Nothing was left out or thinned in this window/)).toBeTruthy();
    expect(screen.getByText('No alert rules')).toBeTruthy();
    expect(screen.getByText(/No suggestion right now/)).toBeTruthy();
    expect(screen.getByText('No noise or budget setting changed in this window.')).toBeTruthy();
    await screen.findByText(/No event budget: Argus stores everything/);
  });

  it('says a server without the view has none yet, and keeps the limits', async () => {
    noiseMock.viewStatus = 404;
    open();
    await screen.findByText('This server has no Noise and budget view yet');
    await screen.findByText('At most 50,000 events a day.');
  });

  it('shows loading, then an error with a retry that recovers', async () => {
    let go: () => void = () => {};
    noiseMock.hold = new Promise<void>((r) => { go = r; });
    noiseMock.viewStatus = 500;
    open();
    await screen.findByText('Loading the Noise and budget view…');
    go();
    const alert = await screen.findByText('The server is temporarily unavailable');
    noiseMock.viewStatus = null;
    noiseMock.hold = null;
    fireEvent.click(within(alert.closest('[role="alert"]') as HTMLElement).getByRole('button', { name: 'Retry' }));
    await region(/Events stored/);
  });

  it('keeps every section on screen at 390 px, nothing fixed wider than the screen', async () => {
    const win = window as unknown as { happyDOM?: { setViewport: (v: { width: number; height: number }) => void } };
    win.happyDOM?.setViewport({ width: 390, height: 844 });
    try {
      open();
      await region(/Alerts per rule/);
      await region(/Noisiest issues/);
      const px = (e: HTMLElement) => Number(/(?:^|;)\s*(?:min-)?width:\s*(\d+)px/.exec(e.getAttribute('style') ?? '')?.[1] ?? 0);
      const wide = [...document.querySelectorAll<HTMLElement>('.page [style]')].filter((e) => px(e) > 390);
      expect(wide).toHaveLength(0);
    } finally {
      win.happyDOM?.setViewport({ width: 1024, height: 768 });
    }
  });
});
