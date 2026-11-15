// Issue priority on the dashboard (docs/adr/0037): the issue list as the daily start page (ordered by
// priority, each row saying why), the "Today" header, calm empty states, the filters, the
// investigation screen's "What to do next", and the alert rule's priority fields.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { mockFetch, mockState, resetMock } from '../mock/handler';
import { g15State } from '../mock/g15';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}

/** Records the query of every issue-list request, then answers from the mock. */
function recordListRequests(): URLSearchParams[] {
  const seen: URLSearchParams[] = [];
  setTransport((input, init) => {
    const url = new URL(input, 'http://argus.mock');
    if (/\/projects\/[^/]+\/issues$/.test(url.pathname)) seen.push(url.searchParams);
    return mockFetch(input, init);
  });
  return seen;
}

const rows = () => [...document.querySelectorAll('.issue-list > li[data-priority]')] as HTMLElement[];

afterEach(() => {
  try { localStorage.clear(); } catch { /* no storage */ }
});

describe('issue list by priority', () => {
  it('lists urgent first, with a badge and the plain-language reason on every row', async () => {
    open('/p/atlas/issues');
    await screen.findByText(/611 users could not finish offer\.submit \(a critical flow\) since release web@2\.14\.0\./);
    const levels = rows().map((r) => r.dataset.priority);
    const rank = (l?: string) => ({ urgent: 3, high: 2, medium: 1, low: 0 } as Record<string, number>)[l ?? ''] ?? -1;
    expect(levels.slice(0, 2)).toEqual(['urgent', 'urgent']);
    expect(levels.every((l, i) => i === 0 || rank(levels[i - 1]) >= rank(l))).toBe(true);
    const first = rows()[0]!;
    expect(within(first).getByText('Urgent')).toBeTruthy();
    // A row whose evidence is thin says so instead of being ranked down.
    const hermes = screen.getByRole('link', { name: 'TypeError: undefined is not a function' }).closest('li')!;
    expect(within(hermes).getByText('High')).toBeTruthy();
    expect(within(hermes).getByText(/Impact may be larger than shown/)).toBeTruthy();
    // Resolved issues come last, without a priority.
    expect(levels[levels.length - 1]).toBe('none');
    // A resolved issue shows no priority badge at all (not "not assessed yet": there is nothing to rank).
    expect(within(rows()[levels.length - 1]!).queryByText('Not assessed yet')).toBeNull();
    // One click from the row to the investigation screen.
    fireEvent.click(within(first).getByRole('link'));
    await screen.findByRole('heading', { level: 1 });
  });

  it('sends the filters and the order the owner picks', async () => {
    const seen = recordListRequests();
    open('/p/atlas/issues');
    await screen.findByText(/611 users could not finish/);
    expect(seen.at(-1)!.get('order')).toBeNull(); // priority is the server's default
    fireEvent.click(screen.getByRole('button', { name: 'Breaks a flow' }));
    await waitFor(() => expect(seen.at(-1)!.get('breaks_flow')).toBe('true'));
    await waitFor(() => expect(rows()).toHaveLength(1));
    fireEvent.click(screen.getByRole('button', { name: 'Breaks a flow' }));
    fireEvent.click(screen.getByRole('button', { name: 'Urgent and high' }));
    await waitFor(() => expect(seen.at(-1)!.get('priority')).toBe('urgent,high'));
    await waitFor(() => expect(rows().every((r) => ['urgent', 'high'].includes(r.dataset.priority!))).toBe(true));
    fireEvent.change(screen.getByLabelText('Platform'), { target: { value: 'android' } });
    await waitFor(() => expect(seen.at(-1)!.get('platform')).toBe('android'));
    fireEvent.change(screen.getByLabelText('Order'), { target: { value: 'last_seen' } });
    await waitFor(() => expect(seen.at(-1)!.get('order')).toBe('last_seen'));
    for (const name of ['New in a release', 'Came back after a fix', 'Has a suspect change', 'Has a triage result', 'No fix attempt yet']) {
      expect(screen.getByRole('button', { name })).toBeTruthy();
    }
  });
});

describe('today header', () => {
  it('says what became urgent since the last visit, the counts per level, regressions and releases with a verdict', async () => {
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    await within(today).findByText('2 issues became urgent');
    const counts = within(today).getByLabelText('Open issues by priority');
    expect(counts.textContent).toContain('2 urgent');
    expect(counts.textContent).toContain('5 high');
    expect(counts.textContent).toContain('1 medium');
    expect(counts.textContent).toContain('0 low');
    expect(within(today).getByText('1 issue came back after a fix')).toBeTruthy();
    // The release's verdict line. An admin's Today also gets a monitoring line naming the same release when its
    // monitoring is not proven (read separately, so it may come first or later): the verdict line is found by its kind.
    const verdict = await waitFor(() => { const li = today.querySelector<HTMLElement>('li[data-kind="release"]'); expect(li).toBeTruthy(); return li!; });
    expect(within(verdict).getByRole('link', { name: 'atlas@3.8.0+212' }).getAttribute('href')).toBe('/p/atlas/releases/r/atlas%403.8.0%2B212');
    expect(within(verdict).getByText('This release made it worse')).toBeTruthy();
    expect(today.querySelectorAll('li[data-kind="release"]')).toHaveLength(1);
  });

  it('counts from the last visit', async () => {
    localStorage.setItem('argus.issues.lastVisit.atlas', new Date(Date.now() - 60_000).toISOString());
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    await within(today).findByText('Nothing new is urgent');
    expect(within(today).getAllByText(/since your last visit/).length).toBeGreaterThan(0);
  });

  it('is calm for a fresh project and a viewer never sees an alarm error', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas-backoffice/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    await within(today).findByText(/No priorities yet\. Argus ranks issues as soon as errors arrive/);
    expect(within(today).queryByRole('alert')).toBeNull();
    await screen.findByText('No issues yet');
  });
});

describe('what to do next', () => {
  it('lists the next actions in order with their state, and the priority with its reasons', async () => {
    open('/p/atlas/issues/412');
    const priority = await screen.findByRole('region', { name: 'Priority' });
    expect(within(priority).getByText('Urgent')).toBeTruthy();
    expect(within(priority).getByText(/611 users could not finish offer\.submit/)).toBeTruthy();
    expect(within(priority).getByText(`New in release web@2.14.0`)).toBeTruthy();
    const next = await screen.findByRole('region', { name: 'What to do next' });
    const steps = [...next.querySelectorAll('[data-step]')].map((s) => s.getAttribute('data-step'));
    expect(steps).toEqual(['cause', 'suspect', 'handoff', 'triage', 'fix', 'verify']);
    expect(within(next).getByRole('link', { name: 'Download the handoff' }).getAttribute('href')).toMatch(/\/handoff\?format=markdown$/);
    // The recorded server has no model provider: the step says what is missing.
    await within(next).findByText(/No model provider is configured on this server/);
    expect(within(next).getByText('Not set up')).toBeTruthy();
    expect(within(next).getByText(/What Argus checks after the fix ships/)).toBeTruthy();
  });

  it('shows a stored triage result with its confidence when a provider is configured', async () => {
    g15State.triage = {
      enabled: true, available: true, latest_run: null, result_run: null,
      result: { outcome: 'hypotheses', status: 'needs_verification',
                hypotheses: [{ statement: 'The offer form reads the price before the quote arrived.', confidence: 'medium', coverage_limits: ['the backend side was not observed'] }] },
    };
    open('/p/atlas/issues/412');
    const next = await screen.findByRole('region', { name: 'What to do next' });
    await within(next).findByText('The offer form reads the price before the quote arrived.');
    expect(within(next).getByText(/Confidence: medium/)).toBeTruthy();
    expect(within(next).getByText(/Evidence limit: the backend side was not observed/)).toBeTruthy();
    expect(within(next).getByText('Result stored')).toBeTruthy();
  });
});

describe('alert rules and priority', () => {
  it('creates a rule for urgent issues only and shows the filter in the list', async () => {
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Urgent to on-call' } });
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'priority' } });
    expect(screen.getByText(/An issue rises to urgent priority/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText('Webhook URL'), { target: { value: 'https://hooks.atlas.example/urgent' } });
    fireEvent.change(screen.getByLabelText('Only for priority at least'), { target: { value: 'high' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await waitFor(() => expect(mockState.alertRules.some((r) => r.name === 'Urgent to on-call')).toBe(true));
    const rule = mockState.alertRules.find((r) => r.name === 'Urgent to on-call')!;
    expect(rule.trigger).toBe('priority');
    expect(rule.min_priority).toBe('high');
    const row = (await screen.findByText('Urgent to on-call')).closest('tr')!;
    expect(within(row).getByText('An issue becomes urgent')).toBeTruthy();
    expect(row.textContent).toContain('priority high and above');
  });

  it('edits the priority filter of an existing rule', async () => {
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'Edit New issues to the on-call hook' }));
    const form = await screen.findByRole('region', { name: 'Edit New issues to the on-call hook' });
    fireEvent.change(within(form).getByLabelText('Only for priority at least'), { target: { value: 'urgent' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Save changes' }));
    await screen.findByText('Alert rule New issues to the on-call hook saved.');
    expect(mockState.alertRules[0]!.min_priority).toBe('urgent');
  });
});
