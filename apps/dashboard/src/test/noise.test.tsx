// The noise and budget controls on the dashboard (docs/adr/0041): mute / snooze and sampling on the issue page,
// the muted filter of the issue list, digest / quiet hours per alert rule, the event budget and the triage model
// and cap. For each: set, the previous value and Undo, the history, a refused write, a failed read, and what a
// viewer sees. Data intake keeps the budget when its limits are saved.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { applyUndo } from '../api/noise';
import { ISSUES } from '../mock/fixtures';
import { g15State } from '../mock/g15';
import { mockFetch, resetMock } from '../mock/handler';
import { DIGEST_RULE, MUTED_ISSUE, NOISY_ISSUE, noiseMock, seedMute } from '../mock/noise';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}

interface Call { method: string; path: string; body: unknown }
/** Records every write (method, path below /api/v1, body), then answers from the mock. */
function recordWrites(): Call[] {
  const calls: Call[] = [];
  setTransport(async (input, init) => {
    const method = (init?.method ?? 'GET').toUpperCase();
    if (method !== 'GET') {
      calls.push({ method, path: new URL(input, 'http://argus.mock').pathname.replace(/^\/api\/v1/, ''), body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined });
    }
    return mockFetch(input, init);
  });
  return calls;
}
const idOf = (shortId: number) => ISSUES.find((i) => i.short_id === shortId)!.id;
const control = async (name: string) => {
  const panel = await screen.findByRole('region', { name: /Noise controls/ });
  await waitFor(() => expect(panel.querySelector(`[data-control="${name}"]`)).toBeTruthy());
  return panel.querySelector(`[data-control="${name}"]`) as HTMLElement;
};

describe('issue page: mute / snooze', () => {
  it('mutes for a week with a reason, says what it replaced, and Undo restores it in one call', async () => {
    const calls = recordWrites();
    open('/p/atlas/issues/391');
    const mute = await control('mute');
    expect(within(mute).getByText('Not muted')).toBeTruthy();
    expect(within(mute).getByText(/Muting only stops alert messages\. Every event is still stored/)).toBeTruthy();
    fireEvent.click(within(mute).getByRole('button', { name: 'Mute alerts…' }));
    const form = within(mute).getByRole('form', { name: 'Mute alerts for this issue' });
    fireEvent.change(within(form).getByLabelText('How long'), { target: { value: '7d' } });
    fireEvent.change(within(form).getByLabelText('Why (optional)'), { target: { value: 'Known, fix ships Friday' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Mute alerts' }));
    await within(mute).findByText(/Muted\. Before: Not muted/);
    const put = calls.find((c) => c.method === 'PUT')!;
    expect(put.path).toBe(`/projects/atlas/issues/${idOf(391)}/mute`);
    const body = put.body as { until: string; until_regression: boolean; until_more_people: null; reason: string };
    expect(body.until_regression).toBe(true);
    expect(body.reason).toBe('Known, fix ships Friday');
    expect(Math.abs(Date.parse(body.until) - (Date.now() + 7 * 86_400_000))).toBeLessThan(60_000);
    expect(await within(mute).findByText(/Alerts for this issue are paused until the first of/)).toBeTruthy();
    expect(within(mute).getByText('Known, fix ships Friday')).toBeTruthy();

    fireEvent.click(within(mute).getByRole('button', { name: 'Undo' }));
    await within(mute).findByText(/Undone\. Back to the value before: Not muted/);
    expect(calls.at(-1)).toEqual({ method: 'DELETE', path: `/projects/atlas/issues/${idOf(391)}/mute`, body: undefined });
    await within(mute).findByText('Not muted');
    expect(noiseMock.mutes.get(idOf(391))?.value).toBeNull();
  });

  it('refuses a mute without an end before asking the server', async () => {
    const calls = recordWrites();
    open('/p/atlas/issues/391');
    const mute = await control('mute');
    fireEvent.click(within(mute).getByRole('button', { name: 'Mute alerts…' }));
    const form = within(mute).getByRole('form', { name: 'Mute alerts for this issue' });
    fireEvent.click(within(form).getByLabelText('A time'));
    fireEvent.click(within(form).getByLabelText('When it comes back after being resolved'));
    fireEvent.click(within(form).getByRole('button', { name: 'Mute alerts' }));
    expect((await within(mute).findByRole('alert')).textContent).toMatch(/a mute always has an end/);
    expect(calls).toHaveLength(0);
  });

  it('mutes until more people are affected and shows the server’s refusal in plain words', async () => {
    const calls = recordWrites();
    noiseMock.writeError = { status: 400, code: 'invalid_mute', message: 'until_more_people must be 1..=10000000' };
    open('/p/atlas/issues/391');
    const mute = await control('mute');
    fireEvent.click(within(mute).getByRole('button', { name: 'Mute alerts…' }));
    const form = within(mute).getByRole('form', { name: 'Mute alerts for this issue' });
    fireEvent.click(within(form).getByLabelText('A time'));
    fireEvent.click(within(form).getByLabelText('When more people are affected'));
    fireEvent.change(within(form).getByLabelText('How many more people'), { target: { value: '25' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Mute alerts' }));
    expect((await within(mute).findByRole('alert')).textContent).toBe('Muting failed: until_more_people must be 1..=10000000');
    expect(calls[0]!.body).toMatchObject({ until: null, until_regression: true, until_more_people: 25 });
  });

  it('shows who muted, when, why and when it ends; Unmute offers Undo; the history names automatic ends', async () => {
    const calls = recordWrites();
    seedMute();
    open(`/p/atlas/issues/${MUTED_ISSUE}`);
    const mute = await control('mute');
    expect(within(mute).getByText('Muted')).toBeTruthy();
    expect(within(mute).getByText(/when the issue comes back after it was resolved/)).toBeTruthy();
    expect(within(mute).getByText(/Muted by deniz@atlas\.example/)).toBeTruthy();
    expect(within(mute).getByText('Known chunk cache problem, fix in 3.2')).toBeTruthy();
    const history = within(mute).getByText('History of changes').closest('details')!;
    const rows = history.querySelectorAll('li');
    expect(rows).toHaveLength(3);
    expect(rows[1]!.getAttribute('data-cause')).toBe('automatic');
    expect(rows[1]!.textContent).toMatch(/Argus: Not muted\..*the mute date passed/);

    fireEvent.click(within(mute).getByRole('button', { name: 'Unmute' }));
    await within(mute).findByText(/Unmuted: alerts are sent again\. Before: Muted until when it comes back after being resolved \(why: Known chunk cache problem, fix in 3\.2\)/);
    fireEvent.click(within(mute).getByRole('button', { name: 'Undo' }));
    await within(mute).findByText(/Undone/);
    const undo = calls.at(-1)!;
    expect(undo.method).toBe('PUT');
    expect(undo.body).toEqual({ until: null, until_regression: true, until_more_people: null, reason: 'Known chunk cache problem, fix in 3.2' });
    await within(mute).findByText(/Alerts for this issue are paused/);
  });

  it('a viewer sees the mute and its history, never a form', async () => {
    resetMock({ canWrite: false });
    seedMute();
    open(`/p/atlas/issues/${MUTED_ISSUE}`);
    const mute = await control('mute');
    expect(within(mute).getByText('Muted')).toBeTruthy();
    expect(within(mute).getByText('Your role can see this setting but not change it.')).toBeTruthy();
    expect(within(mute).queryByRole('button', { name: /Mute|Unmute/ })).toBeNull();
  });

  it('a failed read shows an error with a retry that recovers, the rest of the page stays', async () => {
    noiseMock.status = 500;
    open('/p/atlas/issues/391');
    const panel = await screen.findByRole('region', { name: /Noise controls/ });
    const alerts = await within(panel).findAllByRole('alert');
    expect(alerts[0]!.textContent).toMatch(/The server is temporarily unavailable/);
    await screen.findByRole('heading', { level: 1, name: /Fragment not attached/ });
    noiseMock.status = null;
    fireEvent.click(within(alerts[0]!).getByRole('button', { name: 'Retry' }));
    await control('mute');
  });

  it('shows the loading state while the setting is read', async () => {
    let go: () => void = () => {};
    noiseMock.hold = new Promise<void>((r) => { go = r; });
    open('/p/atlas/issues/391');
    await screen.findByText('Loading the mute setting…');
    go();
    await control('mute');
  });
});

describe('issue page: sampling', () => {
  it('says how many events were only counted, per hour, and that people counts stay exact', async () => {
    open(`/p/atlas/issues/${NOISY_ISSUE}`);
    const s = await control('sampling');
    expect(within(s).getByText('Sampled')).toBeTruthy();
    expect(within(s).getAllByText(/The first 50 events of each hour are kept whole; the rest are only counted/)[0]!.closest('p')!.textContent).toMatch(/^Sampled/);
    expect(within(s).getByTestId('sampled-count').textContent).toBe('1,320 events were only counted, not kept whole.');
    expect(within(s).getByText(/People counts stay exact/)).toBeTruthy();
    expect(within(s).getAllByRole('row')).toHaveLength(7); // header + six hours
    expect(within(s).getAllByRole('row')[1]!.textContent).toMatch(/50320 ?2|50.*320.*2/);
    const history = within(s).getByText('History of changes').closest('details')!;
    expect(history.querySelectorAll('li')).toHaveLength(2);
  });

  it('changes the number kept, Undo puts the previous number back, and sampling can be switched off', async () => {
    const calls = recordWrites();
    open(`/p/atlas/issues/${NOISY_ISSUE}`);
    const s = await control('sampling');
    fireEvent.change(within(s).getByLabelText('Keep whole, per hour'), { target: { value: '20' } });
    fireEvent.click(within(s).getByRole('button', { name: 'Save' }));
    await within(s).findByText(/Saved: the first 20 events of each hour are kept whole\. Before: The first 50 events/);
    expect(calls[0]).toEqual({ method: 'PUT', path: `/projects/atlas/issues/${idOf(NOISY_ISSUE)}/sampling`, body: { keep_per_hour: 20 } });
    fireEvent.click(within(s).getByRole('button', { name: 'Undo' }));
    await within(s).findByText(/Undone/);
    expect(calls[1]).toEqual({ method: 'PUT', path: `/projects/atlas/issues/${idOf(NOISY_ISSUE)}/sampling`, body: { keep_per_hour: 50 } });
    expect(noiseMock.sampling.get(idOf(NOISY_ISSUE))!.value!.keep_per_hour).toBe(50);
    fireEvent.click(await within(s).findByRole('button', { name: 'Keep every event' }));
    await within(s).findByText(/Sampling off: every event is kept whole again/);
    expect(calls[2]!.method).toBe('DELETE');
    await within(s).findByText('All kept');
  });

  it('starts sampling on an issue without it and refuses a number out of range', async () => {
    const calls = recordWrites();
    open('/p/atlas/issues/391');
    const s = await control('sampling');
    expect(within(s).getByText('Every event of this issue is kept whole.')).toBeTruthy();
    expect(within(s).getByText(/No event of this issue was left without its details/)).toBeTruthy();
    fireEvent.change(within(s).getByLabelText('Keep whole, per hour'), { target: { value: '0' } });
    fireEvent.click(within(s).getByRole('button', { name: 'Start sampling' }));
    expect((await within(s).findByRole('alert')).textContent).toMatch(/between 1 and 100,000/);
    expect(calls).toHaveLength(0);
    fireEvent.change(within(s).getByLabelText('Keep whole, per hour'), { target: { value: '100' } });
    fireEvent.click(within(s).getByRole('button', { name: 'Start sampling' }));
    // Two states follow the save: the note at once, then the setting read again, whose history has the change
    // and so also says "Before: Every event kept whole." Each is checked by what only it shows.
    const saved = 'Saved: the first 100 events of each hour are kept whole. Before: Every event kept whole.';
    await within(s).findByText(saved);
    expect(calls).toEqual([{ method: 'PUT', path: `/projects/atlas/issues/${idOf(391)}/sampling`, body: { keep_per_hour: 100 } }]);
    await within(s).findByText('Sampled');
    const rows = within(s).getByText('History of changes').closest('details')!.querySelectorAll('li');
    expect(rows).toHaveLength(1);
    expect(rows[0]!.querySelector('.muted')!.textContent).toBe('Before: Every event kept whole.');
    expect(within(s).getByText(saved)).toBeTruthy(); // the note stays after the read
  });

  it('labels the one automatic triage run and the manual re-runs', async () => {
    g15State.triage = { automatic_run: { run_id: 'r1', issue_id: idOf(NOISY_ISSUE), at: new Date(Date.now() - 86_400_000).toISOString(), trigger: 'new_issue' },
      runs: [{ run_id: 'r3', run_kind: 'manual' }, { run_id: 'r2', run_kind: 'manual' }, { run_id: 'r1', run_kind: 'automatic' }], enabled: true, available: true, result: null };
    open(`/p/atlas/issues/${NOISY_ISSUE}`);
    const line = await screen.findByTestId('triage-runs');
    expect(line.textContent).toMatch(/Automatic triage ran once for this issue .*; it will not run on its own again, even if the issue comes back\. 2 manual re-runs started by hand\./);
  });
});

describe('issue list: muted issues', () => {
  it('leaves muted issues out of the default list, says how many, and shows them on request with a badge', async () => {
    seedMute();
    open('/p/atlas/issues');
    await screen.findByRole('link', { name: /TypeError: undefined is not a function/ });
    await waitFor(() => expect(screen.queryByRole('link', { name: /ChunkLoadError/ })).toBeNull());
    const rows = () => screen.getAllByRole('listitem').filter((li) => li.querySelector('.issue-title'));
    const shown = rows().length;
    expect((await screen.findByTestId('muted-hidden')).textContent).toBe('1 hidden: their alerts are paused');
    fireEvent.change(screen.getByLabelText('Muted issues'), { target: { value: 'only' } });
    const link = await screen.findByRole('link', { name: /ChunkLoadError/ });
    expect(within(link.closest('li')!).getByText('Muted')).toBeTruthy();
    await waitFor(() => expect(screen.getAllByRole('listitem').filter((li) => li.querySelector('.issue-title'))).toHaveLength(1));
    fireEvent.change(screen.getByLabelText('Muted issues'), { target: { value: 'include' } });
    // Every issue of the list, the muted one included: one more than the default list showed.
    await waitFor(() => expect(rows()).toHaveLength(shown + 1));
  });

  it('says nothing is muted when the "only muted" list is empty', async () => {
    open('/p/atlas/issues?muted=only');
    await screen.findByText('No issues match these filters');
  });
});

describe('alert rules: digest and quiet hours', () => {
  it('lists every rule with when it sends, and the held alerts of a digest rule', async () => {
    open('/p/atlas/alerts');
    await screen.findByRole('region', { name: /All rules/ });
    const lines = await waitFor(() => { const l = [...document.querySelectorAll('[data-delivery]')]; expect(l).toHaveLength(4); return l; });
    expect(lines.map((l) => l.textContent)).toEqual(['Sent at once.', 'Sent at once.', 'Collected into one message every hour.', 'Sent at once.']) // oldest rule first;
    fireEvent.click(screen.getByRole('button', { name: 'When Regressions to #mobile sends' }));
    const editor = await screen.findByRole('region', { name: 'When Regressions to #mobile sends' });
    expect((await within(editor).findByTestId('held')).textContent).toMatch(/3 waiting.*alerts are held and go out as one message/);
    expect(within(editor).getByText('History of changes').closest('details')!.querySelectorAll('li')).toHaveLength(1);
  });

  it('sets quiet hours, says what it replaced, and Undo puts the digest back', async () => {
    const calls = recordWrites();
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'When Regressions to #mobile sends' }));
    const editor = await screen.findByRole('region', { name: 'When Regressions to #mobile sends' });
    const form = await within(editor).findByRole('form', { name: 'Delivery of Regressions to #mobile' });
    fireEvent.change(within(form).getByLabelText('Collect alerts'), { target: { value: '' } });
    fireEvent.click(within(form).getByLabelText('Quiet hours: send nothing at night'));
    fireEvent.change(within(form).getByLabelText('Quiet from'), { target: { value: '23:00' } });
    fireEvent.change(within(form).getByLabelText('Until'), { target: { value: '07:30' } });
    fireEvent.change(within(form).getByLabelText('Time zone'), { target: { value: 'Europe/Istanbul' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Save' }));
    await within(editor).findByText(/Saved: Nothing is sent from 23:00 to 07:30 \(Europe\/Istanbul\).*Urgent issues still go out at once\. Before: Collected into one message every hour\./);
    expect(calls[0]).toEqual({ method: 'PUT', path: `/projects/atlas/alert-rules/${DIGEST_RULE}/delivery`, body: { digest_minutes: null, quiet_hours: { start: '23:00', end: '07:30', timezone: 'Europe/Istanbul', urgent_bypass: true } } });
    await waitFor(() => expect(document.querySelectorAll('[data-delivery]')[2]!.textContent).toMatch(/Nothing is sent from 23:00/));
    fireEvent.click(within(editor).getByRole('button', { name: 'Undo' }));
    await within(editor).findByText(/Undone/);
    expect(calls[1]).toEqual({ method: 'PUT', path: `/projects/atlas/alert-rules/${DIGEST_RULE}/delivery`, body: { digest_minutes: 60, quiet_hours: null } });
    await waitFor(() => expect(document.querySelectorAll('[data-delivery]')[2]!.textContent).toMatch(/every hour/));
  });

  it('shows the server’s refusal of an unknown time zone', async () => {
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'When New issues to the on-call hook sends' }));
    const editor = await screen.findByRole('region', { name: 'When New issues to the on-call hook sends' });
    const form = await within(editor).findByRole('form');
    fireEvent.click(within(form).getByLabelText('Quiet hours: send nothing at night'));
    fireEvent.change(within(form).getByLabelText('Time zone'), { target: { value: 'not a zone' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Save' }));
    expect((await within(editor).findByRole('alert')).textContent).toMatch(/is not a time zone name/);
  });

  it('a viewer sees when each rule sends, without a form', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'When Regressions to #mobile sends' }));
    const editor = await screen.findByRole('region', { name: 'When Regressions to #mobile sends' });
    await within(editor).findByText('Your role can see this setting but not change it.');
    expect(within(editor).queryByRole('form')).toBeNull();
  });
});

describe('noise and budget page: the event budget', () => {
  it('shows use against the budget, what it does now, what is kept, and what was left out', async () => {
    open('/p/atlas/noise');
    await screen.findByRole('heading', { level: 1, name: 'Noise and budget' });
    const panel = await screen.findByRole('region', { name: /Event budget/ });
    await within(panel).findByText('At most 50,000 events a day.');
    expect(within(panel).getByText('41,200').closest('p')!.textContent).toMatch(/41,200 of 50,000 events stored this day \(82/);
    expect(within(panel).getByRole('img', { name: /Events stored against the budget: 41,200 of 50,000/ })).toBeTruthy();
    expect(panel.querySelector('[data-stage="shedding_low"]')!.textContent).toMatch(/Saving.*network requests, page changes, app lifecycle and debug events are no longer stored/);
    expect(within(panel).getByTestId('budget-dropped').textContent).toMatch(/830 events were not stored/);
    const kept = [...panel.querySelectorAll('.noise-classes li')].map((li) => li.textContent);
    expect(kept).toEqual([
      'Network requests, page and screen changes, app lifecycle, plain health events and anything at debug level: not stored from 80 % of the budget.',
      'Business steps and server spans: not stored once the budget is used up.',
      'Sessions: always kept (release health counts them).',
      'Errors: always kept.',
      'Crashes: always kept.',
    ]);
  });

  it('changes the budget, Undo restores it, and it can be turned off', async () => {
    const calls = recordWrites();
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: /Event budget/ });
    await within(panel).findByText('At most 50,000 events a day.');
    fireEvent.change(within(panel).getByLabelText('Period'), { target: { value: 'month' } });
    fireEvent.change(within(panel).getByLabelText('At most, events'), { target: { value: '1000000' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    await within(panel).findByText(/Saved: At most 1,000,000 events a month\. Before: At most 50,000 events a day\./);
    expect(calls[0]).toEqual({ method: 'PUT', path: '/projects/atlas/settings/event-budget', body: { period: 'month', max_events: 1_000_000 } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Undo' }));
    await within(panel).findByText(/Undone/);
    expect(calls[1]!.body).toEqual({ period: 'day', max_events: 50_000 });
    fireEvent.click(await within(panel).findByRole('button', { name: 'Turn the budget off' }));
    await within(panel).findByText(/The event budget is off\. Before: At most 50,000 events a day\./);
    expect(calls[2]).toEqual({ method: 'PUT', path: '/projects/atlas/settings/event-budget', body: null });
    await within(panel).findByText(/No event budget: Argus stores everything/);
    expect(within(panel).getByText('History of changes').closest('details')!.querySelectorAll('li').length).toBe(4);
  });

  it('refuses a budget that is not a whole number, and shows a refused write', async () => {
    const calls = recordWrites();
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: /Event budget/ });
    await within(panel).findByText('At most 50,000 events a day.');
    fireEvent.change(within(panel).getByLabelText('At most, events'), { target: { value: '12.5' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    expect((await within(panel).findByRole('alert')).textContent).toMatch(/whole number of events/);
    expect(calls).toHaveLength(0);
    noiseMock.writeError = { status: 403, code: 'forbidden', message: 'viewer role cannot modify data' };
    fireEvent.change(within(panel).getByLabelText('At most, events'), { target: { value: '60000' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(within(panel).getByRole('alert').textContent).toBe('You cannot change this: viewer role cannot modify data.'));
  });

  it('is calm for a project without a budget, and a viewer gets no form', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas-backoffice/noise');
    const panel = await screen.findByRole('region', { name: /Event budget/ });
    await within(panel).findByText(/No event budget/);
    expect(within(panel).getByText('Your role can see the budget but not change it.')).toBeTruthy();
    expect(within(panel).queryByRole('button', { name: /Set the budget/ })).toBeNull();
  });

  it('shows a failed read with a retry', async () => {
    noiseMock.status = 503;
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: /Event budget/ });
    const alert = await within(panel).findByRole('alert');
    noiseMock.status = null;
    fireEvent.click(within(alert).getByRole('button', { name: 'Retry' }));
    await within(panel).findByText('At most 50,000 events a day.');
  });
});

// The page has two triage landmarks: "Triage cost" (the view above, read separately) and "Triage" (these
// settings). The settings are found by their exact name, whichever of the two answers arrives first.
describe('noise and budget page: triage model and cap', () => {
  it('offers only priced models, explains the one automatic run, and shows spend against the cap', async () => {
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: 'Triage' });
    await within(panel).findByText(/at most \$150 a month/);
    const options = [...(within(panel).getByLabelText('Model') as HTMLSelectElement).options].map((o) => o.value);
    expect(options).toEqual(noiseMock.triage.value ? ['claude-fable-5', 'claude-fable-5-1', 'claude-fable-5-2', 'claude-haiku-5-5', 'claude-opus-5', 'claude-opus-5-5', 'claude-sonnet-5', 'claude-sonnet-5-5'] : []);
    expect(within(panel).getByText(/Prices checked 2026-11-14/)).toBeTruthy();
    expect(within(panel).getByTestId('triage-once').textContent).toMatch(/at most once per issue.*labelled “manual”/);
    expect(within(panel).getByText('$42.12').closest('p')!.textContent).toMatch(/spent in .* of \$150 \(61 model calls\)/);
  });

  it('saves the model and cap with the other settings unchanged, and Undo restores them', async () => {
    const calls = recordWrites();
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: 'Triage' });
    await within(panel).findByText(/at most \$150 a month/);
    fireEvent.change(within(panel).getByLabelText('Model'), { target: { value: 'claude-sonnet-5-5' } });
    fireEvent.change(within(panel).getByLabelText('Monthly cap (US dollars)'), { target: { value: '40' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    await within(panel).findByText(/Saved: On, model claude-sonnet-5-5, at most \$40 a month\. Before: On, model claude-opus-5-5, at most \$150 a month\./);
    expect(calls[0]).toEqual({ method: 'PUT', path: '/projects/atlas/settings/triage', body: { enabled: true, monthly_budget_usd_cents: 4000, max_rounds: 3, min_level: 'error', triggers: ['new_issue', 'regression'], model: 'claude-sonnet-5-5' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Undo' }));
    await within(panel).findByText(/Undone/);
    expect((calls[1]!.body as { model: string; monthly_budget_usd_cents: number })).toMatchObject({ model: 'claude-opus-5-5', monthly_budget_usd_cents: 15_000 });
    await waitFor(() => expect((within(panel).getByLabelText('Model') as HTMLSelectElement).value).toBe('claude-opus-5-5'));
  });

  it('never saves a stored model without a price, and says why', async () => {
    const calls = recordWrites();
    noiseMock.triage.value = { ...noiseMock.triage.value!, model: 'claude-mystery-1' };
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: 'Triage' });
    await within(panel).findByText('claude-mystery-1 (no price on this server)');
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    expect((await within(panel).findByRole('alert')).textContent).toMatch(/has no price on the server/);
    expect(calls).toHaveLength(0);
  });

  it('explains a server without a provider key and a cap of 0', async () => {
    noiseMock.triage.available = false;
    noiseMock.triage.value = { ...noiseMock.triage.value!, enabled: false };
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: 'Triage' });
    await within(panel).findByText(/the server has no model provider key/);
    expect((within(panel).getByLabelText('Run triage on new issues') as HTMLInputElement).disabled).toBe(true);
    noiseMock.triage.available = true;
  });

  it('shows the server’s refusal codes as sentences', async () => {
    noiseMock.writeError = { status: 400, code: 'unknown_model_price', message: 'model has no price' };
    open('/p/atlas/noise');
    const panel = await screen.findByRole('region', { name: 'Triage' });
    await within(panel).findByText(/at most \$150 a month/);
    fireEvent.click(within(panel).getByRole('button', { name: 'Save' }));
    expect((await within(panel).findByRole('alert')).textContent).toMatch(/This model has no price on the server, so Argus could not keep to the monthly cap/);
  });
});

describe('data intake keeps the event budget', () => {
  it('sends the stored budget with the limits, so saving them never switches the budget off', async () => {
    g15State.ingest = { event_budget: { period: 'day', max_events: 50_000 } };
    const before = g15State.ingest;
    open('/p/atlas/intake');
    const limits = await screen.findByRole('region', { name: 'Limits and sampling' });
    fireEvent.change(await within(limits).findByLabelText('Errors per minute at most'), { target: { value: '600' } });
    fireEvent.click(within(limits).getByRole('button', { name: 'Save limits' }));
    await within(limits).findByText(/Saved\./);
    expect(g15State.ingest).not.toBe(before); // the limits were saved (a new body) ...
    expect(g15State.ingest).toMatchObject({ event_budget: { period: 'day', max_events: 50_000 } }); // ... with the budget in it
  });
});

describe('undo safety and the narrow screen', () => {
  it('refuses an undo that does not point at this project’s own settings', async () => {
    await expect(applyUndo('atlas', { method: 'PUT', path: 'projects/other/settings/event-budget', body: null })).rejects.toMatchObject({ code: 'invalid_undo' });
    await expect(applyUndo('atlas', { method: 'POST', path: 'projects/atlas/settings/event-budget', body: null })).rejects.toMatchObject({ code: 'invalid_undo' });
    await expect(applyUndo('atlas', { method: 'PUT', path: 'projects/atlas/../x', body: null })).rejects.toMatchObject({ code: 'invalid_undo' });
  });

  it('keeps every control on screen at 390 px, nothing fixed wider than the screen', async () => {
    const win = window as unknown as { happyDOM?: { setViewport: (v: { width: number; height: number }) => void } };
    win.happyDOM?.setViewport({ width: 390, height: 844 });
    try {
      open(`/p/atlas/issues/${NOISY_ISSUE}`);
      await control('sampling');
      await control('mute');
      const px = (e: HTMLElement) => Number(/(?:^|;)\s*(?:min-)?width:\s*(\d+)px/.exec(e.getAttribute('style') ?? '')?.[1] ?? 0);
      const wide = [...document.querySelectorAll<HTMLElement>('.noise-issue [style]')].filter((e) => px(e) > 390);
      expect(wide).toHaveLength(0);
    } finally {
      win.happyDOM?.setViewport({ width: 1024, height: 768 });
    }
  });
});
