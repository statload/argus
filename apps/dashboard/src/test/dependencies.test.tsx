// Dependencies (outgoing calls) and dependency alert rules: the screens over `dependencies`,
// `dependencies/{fingerprint}` and the `dependency` trigger of `alert-rules`, rendered through the
// whole app against the in-memory mock server.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { DEP, HOSTILE_SHAPE, ISSUE } from '../mock/fixtures';
import { mockFetch, mockState } from '../mock/handler';
import { fillBuckets, fmtRate } from '../pages/DependenciesPage';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const heading = (name: string | RegExp, level = 1) => screen.findByRole('heading', { level, name });
const type = (label: string | RegExp, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });
const rowOf = (el: HTMLElement) => el.closest('tr')!;

/** Records every request URL (and POST body) while still answering from the mock server. */
function recordRequests() {
  const calls: Array<{ url: string; method: string; body: unknown }> = [];
  setTransport((input, init) => {
    calls.push({ url: input, method: init?.method ?? 'GET', body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined });
    return mockFetch(input, init);
  });
  return calls;
}

describe('fillBuckets', () => {
  it('fills a sparse series on the bucket grid between from and to', () => {
    const filled = fillBuckets(
      [{ at: '2026-11-14T09:10:00Z', calls: 5, errors: 1, error_rate: 0.2, p95_ms: 3 }],
      { from: '2026-11-14T09:00:00Z', to: '2026-11-14T09:30:00Z', bucket_secs: 300 },
    );
    expect(filled.map((b) => b.at.slice(11, 16))).toEqual(['09:00', '09:05', '09:10', '09:15', '09:20', '09:25']);
    expect(filled.map((b) => b.calls)).toEqual([0, 0, 5, 0, 0, 0]);
  });

  it('formats error rates as percentages', () => {
    expect([fmtRate(0.35), fmtRate(0.001), fmtRate(0.015), fmtRate(0), fmtRate(null)]).toEqual(['35%', '0.1%', '1.5%', '0%', '–']);
  });
});

describe('dependencies list', () => {
  it('lists call shapes firing first with error rate, p95, firing badge and issue count', async () => {
    open('/p/atlas/dependencies');
    await heading('Dependencies');
    const offers = within(rowOf(await screen.findByRole('link', { name: 'SELECT offers' })));
    expect(offers.getByText('Firing')).toBeTruthy();
    expect(offers.getByText('db errors')).toBeTruthy();
    expect(offers.getByText('1,200')).toBeTruthy();
    expect(offers.getByText('35%')).toBeTruthy();
    expect(offers.getByText('5.00 s')).toBeTruthy();
    expect(offers.getByText('SELECT … FROM offers WHERE id = ?')).toBeTruthy();
    expect(offers.getByRole('link', { name: /^Alert issue #/ }).getAttribute('href')).toBe(`/p/atlas/issues/${ISSUE.monitorFailed}`);
    expect(offers.getByText('2')).toBeTruthy();

    const redis = within(rowOf(screen.getByRole('link', { name: 'GET session:*' })));
    expect(redis.getByText('Not firing')).toBeTruthy();
    expect(redis.getByText('0.033%')).toBeTruthy();
    expect(within(rowOf(screen.getByRole('link', { name: 'POST pricing.internal /v2/quote' }))).getByText('shape withheld or unknown')).toBeTruthy();

    // firing first, then by errors
    const order = screen.getAllByRole('row').slice(1).map((r) => r.querySelector('td a')!.textContent);
    expect(order).toEqual(['SELECT offers', 'GET session:*', 'POST pricing.internal /v2/quote']);
    expect(screen.getByText(/untrusted data captured from applications/)).toBeTruthy();
  });

  it('refetches when the window changes and keeps it in the row links', async () => {
    const calls = recordRequests();
    open('/p/atlas/dependencies');
    await screen.findByText('1,200');
    expect(calls.filter((c) => c.url.includes('/dependencies')).at(-1)!.url).toContain('window=24h');
    fireEvent.change(screen.getByLabelText('Time window'), { target: { value: '1h' } });
    await screen.findByText('60');
    expect(screen.queryByText('1,200')).toBeNull();
    expect(calls.filter((c) => c.url.includes('/dependencies')).at(-1)!.url).toContain('window=1h');
    expect(screen.getByRole('link', { name: 'SELECT offers' }).getAttribute('href')).toBe(`/p/atlas/dependencies/${DEP.offersSelect}?window=1h`);

    fireEvent.change(screen.getByLabelText('Time window'), { target: { value: '7d' } });
    type('Environment', 'production');
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    await screen.findByText(/not split by environment: the environment filter was not applied/);
    expect(calls.at(-1)!.url).toContain('window=7d');
    expect(calls.at(-1)!.url).toContain('environment=production');
  });

  it('shows an empty state for an environment without calls and for an empty project', async () => {
    const first = open('/p/atlas/dependencies?environment=staging');
    await heading('No dependency calls in this window', 2);
    first.unmount();
    open('/p/atlas-backoffice/dependencies');
    await heading('No dependency calls in this window', 2);
  });

  it('renders a hostile captured shape as literal text and creates no element from it', async () => {
    const { container } = open('/p/atlas/dependencies');
    const shape = await screen.findByText(HOSTILE_SHAPE);
    expect(shape.tagName).toBe('CODE');
    expect(shape.children).toHaveLength(0);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('[onerror]')).toBeNull();
  });
});

describe('dependency detail', () => {
  it('renders totals, the gap-filled series, baseline, alert state, alert issue, linked issues and notes', async () => {
    open('/p/atlas/dependencies');
    fireEvent.click(await screen.findByRole('link', { name: 'SELECT offers' }));
    await heading('Dependency');
    const totals = within(screen.getByRole('region', { name: 'Totals' }));
    expect(totals.getByText('1,200')).toBeTruthy();
    expect(totals.getByText('420')).toBeTruthy();
    expect(totals.getByText('35%')).toBeTruthy();
    expect(totals.getByText('4.1 ms')).toBeTruthy();
    expect(totals.getByText('5.00 s')).toBeTruthy();

    // 5 sparse buckets from the API, drawn as the full 24 h grid of 5-minute columns
    expect(screen.getAllByTestId('dep-bucket')).toHaveLength(288);
    expect(document.querySelectorAll('.chart .bar.zero')).toHaveLength(283);
    expect(screen.getByRole('img', { name: /Calls per 5 min: 1,200 calls/ })).toBeTruthy();

    const baseline = within(screen.getByRole('table', { name: 'Baseline by release' }));
    expect(baseline.getAllByRole('row')).toHaveLength(4);
    expect(within(rowOf(baseline.getByText('api@2.0.0'))).getByText('9%')).toBeTruthy();
    expect(within(rowOf(baseline.getByText('All releases'))).getByText('0.1%')).toBeTruthy();

    const alerts = within(screen.getByRole('region', { name: /Alert rules/ }));
    expect(within(rowOf(alerts.getByText('db errors'))).getByText('Firing')).toBeTruthy();
    expect(alerts.getByRole('link', { name: /^#\d+ Dependency postgresql SELECT offers$/ }).getAttribute('href')).toBe(`/p/atlas/issues/${ISSUE.monitorFailed}`);

    const linked = within(screen.getByRole('region', { name: /Linked issues/ }));
    expect(linked.getByRole('link', { name: '#377 OfferLimitError: Open offer limit reached for this buyer' }).getAttribute('href')).toBe(`/p/atlas/issues/${ISSUE.nodeLimit}`);
    expect(linked.getByRole('link', { name: /^#331 TRPCClientError/ })).toBeTruthy();
    expect(within(rowOf(linked.getByRole('link', { name: /^#377/ }))).getByText('9')).toBeTruthy();

    expect(screen.getByText(/the SDK sees only the outcome of the call/)).toBeTruthy();
  });

  it('fills the 1h window with 12 buckets and shows the hostile shape as text', async () => {
    const { container } = open(`/p/atlas/dependencies/${DEP.redisSession}?window=1h`);
    await heading('Dependency');
    await waitFor(() => expect(screen.getAllByTestId('dep-bucket')).toHaveLength(12));
    expect(screen.getByText(HOSTILE_SHAPE)).toBeTruthy();
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getByText(/No SDK call statistics/)).toBeTruthy();
    expect(screen.getByText('No issue is linked to this call.')).toBeTruthy();
  });

  it('reports an unknown and a malformed fingerprint', async () => {
    const first = open('/p/atlas/dependencies/dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa');
    await heading('This dependency was not found', 2);
    first.unmount();
    open('/p/atlas/dependencies/not-a-fingerprint');
    await heading('The dependency could not be loaded', 2);
    expect(screen.getByText(/invalid_fingerprint, HTTP 400/)).toBeTruthy();
  });
});

describe('dependency alert rules', () => {
  it('creates a dependency rule with a fraction error rate, window seconds and recovery', async () => {
    const calls = recordRequests();
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'db errors to the hook');
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'dependency' } });
    expect(screen.queryByLabelText('Minimum level')).toBeNull();
    type('Webhook URL', 'https://example.com/hooks/argus');
    type('Error rate at least (%)', '5');
    type('p95 at least (ms)', '2000');
    type('Minimum calls', '50');
    fireEvent.change(screen.getByLabelText('Window (minutes)'), { target: { value: '15' } });
    fireEvent.change(screen.getByLabelText('System'), { target: { value: 'postgresql' } });
    fireEvent.click(screen.getByLabelText('Also notify on recovery'));
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByRole('region', { name: 'Signing secret, shown once' });

    const post = calls.find((c) => c.method === 'POST' && c.url.endsWith('/alert-rules'))!;
    expect(post.body).toEqual({
      name: 'db errors to the hook', trigger: 'dependency', channel: 'webhook', webhook_url: 'https://example.com/hooks/argus', cooldown_secs: 3600,
      notify_recovery: true, dep_error_rate: 0.05, dep_p95_ms: 2000, dep_min_calls: 50, dep_window_secs: 900, dep_system: 'postgresql',
    });
    expect(mockState.alertRules.at(-1)).toMatchObject({ trigger: 'dependency', dep_error_rate: 0.05, dep_window_secs: 900, notify_recovery: true });

    const row = within(rowOf(await screen.findByText('db errors to the hook')));
    expect(row.getByText('Dependency')).toBeTruthy();
    expect(row.getByTestId('dep-thresholds').textContent).toBe('error rate at least 5% or p95 at least 2.00 s, with at least 50 calls in 15 min · PostgreSQL');
    expect(rowOf(screen.getByText('db errors to the hook')).textContent).toContain('recovery messages');
  });

  it('refuses a dependency rule without thresholds or with an out-of-range p95, without calling the server', async () => {
    const calls = recordRequests();
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'no thresholds');
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'dependency' } });
    type('Webhook URL', 'https://example.com/hooks/argus');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    expect((await screen.findByRole('alert')).textContent).toBe('A dependency rule needs at least one threshold: an error rate, a p95 latency, or both.');

    type('p95 at least (ms)', '60001');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByText('p95 must be more than 0 and at most 60,000 ms.');
    expect(screen.getByLabelText('p95 at least (ms)').getAttribute('aria-invalid')).toBe('true');

    type('p95 at least (ms)', '');
    type('Error rate at least (%)', '150');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByText('Error rate must be more than 0% and at most 100%.');

    expect(calls.filter((c) => c.method === 'POST')).toHaveLength(0);
    expect(mockState.alertRules).toHaveLength(4);
  });

  it('offers the recovery checkbox only for monitor and dependency rules, and sends no dep fields for others', async () => {
    const calls = recordRequests();
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    expect(screen.queryByLabelText('Also notify on recovery')).toBeNull();
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'monitor' } });
    expect(screen.getByLabelText('Also notify on recovery')).toBeTruthy();
    type('Name', 'jobs with recovery');
    type('Webhook URL', 'https://example.com/hooks/jobs');
    fireEvent.click(screen.getByLabelText('Also notify on recovery'));
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByRole('region', { name: 'Signing secret, shown once' });
    const body = calls.find((c) => c.method === 'POST')!.body as Record<string, unknown>;
    expect(body).toMatchObject({ trigger: 'monitor', notify_recovery: true, min_level: 'error' });
    expect(Object.keys(body).filter((k) => k.startsWith('dep_'))).toEqual([]);
  });
});
