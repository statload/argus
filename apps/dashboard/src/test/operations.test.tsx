// Web Vitals, monitors and alert rules: the screens over `stats/web-vitals`, `monitors` and
// `alert-rules`, rendered through the whole app against the in-memory mock server.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it, vi } from 'vitest';
import { Root } from '../App';
import { setTransport } from '../api/client';
import { ISSUE, RULE } from '../mock/fixtures';
import { mockFetch, mockState, resetMock } from '../mock/handler';
import { fmtVital } from '../pages/WebVitalsPage';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const heading = (name: string | RegExp, level = 1) => screen.findByRole('heading', { level, name });
const rowOf = (text: string) => screen.getByText(text).closest('tr')!;
const type = (label: string | RegExp, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } });

/** The server is down for GETs under `match`; everything else is the mock server. */
function failGets(match: string) {
  setTransport((input, init) =>
    input.includes(match) && (init?.method ?? 'GET') === 'GET'
      ? Promise.resolve(new Response(JSON.stringify({ error: { code: 'storage_unavailable', message: 'temporarily unavailable' } }), { status: 503, headers: { 'Retry-After': '5' } }))
      : mockFetch(input, init));
}

describe('web vitals', () => {
  it('lists routes busiest first with p75 in the right unit, the API rating and sample counts', async () => {
    open('/p/atlas/vitals');
    await heading('Web Vitals');
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(8));
    const views = screen.getAllByRole('row').slice(1).map((r) => r.querySelectorAll('td')[1]!.textContent);
    expect(views).toEqual(['4,812', '3,920', '2,204', '1,310', '402', '72', '57']);

    const good = within(rowOf('/offers/[id]'));
    expect(good.getByText('2,141 ms').className).toContain('good');
    expect(good.getAllByText('Good')).toHaveLength(5);
    expect(good.getAllByText('3,630 samples')).toHaveLength(3); // LCP, TTFB and FCP: one per full page load
    expect(good.getByText('0.040')).toBeTruthy();

    const mid = within(rowOf('/'));
    expect(mid.getByText('2,890 ms').className).toContain('warn');
    expect(mid.getAllByText('Needs improvement')).toHaveLength(5);
    expect(mid.getByText('3,480 samples')).toBeTruthy();
    expect(mid.getByText('0.12')).toBeTruthy();

    const poor = within(rowOf('/search'));
    expect(poor.getByText('4,310 ms').className).toContain('bad');
    expect(poor.getByText('0.31').className).toContain('bad');
    expect(poor.getAllByText('Poor')).toHaveLength(5);
    expect(poor.getByText('1,988 samples')).toBeTruthy();

    // a route reached by client-side navigation has no LCP / TTFB / FCP
    expect(within(rowOf('/account/settings')).getAllByText('not reported')).toHaveLength(3);
    expect(screen.getByText('(unknown route)')).toBeTruthy();

    expect(screen.getByText(/sampled by the SDK and delivered to the server/)).toBeTruthy();
    expect(screen.getByText(/Vitals are reported by clients when the page is hidden/)).toBeTruthy();
  });

  it('shows the rating the API sent instead of computing one', async () => {
    setTransport(async (input, init) => {
      const res = await mockFetch(input, init);
      if (!input.includes('/stats/web-vitals')) return res;
      const body = await res.json();
      body.data = [{ route: '/odd', page_views: 9, metrics: { lcp: { p75: 9000, samples: 9, rating: 'good' }, inp: { p75: 50, samples: 2 } } }];
      return new Response(JSON.stringify(body), { status: 200 });
    });
    open('/p/atlas/vitals');
    const row = within((await screen.findByText('/odd')).closest('tr')!);
    expect(row.getByText('9,000 ms').className).toContain('good');
    expect(row.getByText('Good')).toBeTruthy();
    expect(row.getByText('9 samples')).toBeTruthy();
    expect(row.getByText('Not rated')).toBeTruthy();
    expect(row.getByText('50 ms').className).toBe('badge'); // neutral: no rating colour
  });

  it('formats milliseconds and the unitless CLS score', () => {
    expect(fmtVital('lcp', 2140.5)).toBe('2,141 ms');
    expect(fmtVital('ttfb', 0)).toBe('0 ms');
    expect(fmtVital('cls', 0.004)).toBe('0.004');
    expect(fmtVital('cls', 0.1)).toBe('0.10');
    expect(fmtVital('cls', 0)).toBe('0.00');
  });

  it('asks the server again when the time window changes', async () => {
    open('/p/atlas/vitals');
    await screen.findByText('4,812');
    fireEvent.change(screen.getByLabelText('Time window'), { target: { value: '1' } });
    await waitFor(() => expect(within(rowOf('/offers/[id]')).getByText('201')).toBeTruthy());
  });

  it('explains where the data comes from when there is none', async () => {
    open('/p/atlas-backoffice/vitals');
    await heading('No Web Vitals in this window', 2);
    expect(screen.getByText(/These numbers come from the browser SDK/)).toBeTruthy();
  });

  it('shows an error state and recovers on retry', async () => {
    failGets('/stats/web-vitals');
    open('/p/atlas/vitals');
    await heading('The server is temporarily unavailable', 2);
    expect(screen.getByRole('alert').textContent).toMatch(/storage_unavailable, HTTP 503/);
    setTransport(mockFetch);
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText('/offers/[id]');
  });
});

describe('monitors', () => {
  it('lists state, schedule, last check-in, next expected run and the linked issue', async () => {
    open('/p/atlas/monitors');
    await heading('Monitors');
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(6));

    const missed = within(rowOf('nightly-report'));
    expect(missed.getByText('Missed').className).toContain('bad');
    expect(missed.getByText('0 3 * * *')).toBeTruthy();
    expect(missed.getByText('Europe/Istanbul')).toBeTruthy();
    expect(missed.getByText('grace 5 min · max runtime 30 min')).toBeTruthy();
    expect(missed.getByText(/took 6 min 52 s · production/)).toBeTruthy();
    expect(missed.getByRole('link', { name: 'Issue of monitor nightly-report' }).getAttribute('href')).toBe(`/p/atlas/issues/${ISSUE.monitorMissed}`);

    const ok = within(rowOf('billing-sync'));
    expect(ok.getByText('OK').className).toContain('good');
    expect(ok.getByText('every 5 min')).toBeTruthy();
    expect(ok.getByText('2 min ago')).toBeTruthy();
    expect(ok.getByText(/took 8\.42 s/)).toBeTruthy();
    expect(ok.getByText(/^in \d min$/)).toBeTruthy();
    expect(ok.getByText('none')).toBeTruthy();

    expect(within(rowOf('mail-digest')).getByText('Failed')).toBeTruthy();
    const pending = within(rowOf('cache-warmup'));
    expect(pending.getByText('Pending')).toBeTruthy();
    expect(pending.getByText('never')).toBeTruthy();
    const off = within(rowOf('legacy-export'));
    expect(off.getByText('Disabled')).toBeTruthy();
    expect(off.getByText('disabled')).toBeTruthy();

    expect(screen.getByText(/State is as of the last evaluation/)).toBeTruthy();
  });

  it('the linked issue opens', async () => {
    open('/p/atlas/monitors');
    fireEvent.click(await screen.findByRole('link', { name: 'Issue of monitor nightly-report' }));
    await heading('Monitor nightly-report: missed check-in');
  });

  it('shows an empty state and an error state', async () => {
    open('/p/atlas-backoffice/monitors');
    await heading('No monitors yet', 2);
    failGets('/monitors');
    open('/p/atlas/monitors');
    await heading('The server is temporarily unavailable', 2);
  });

  it('declares a monitor and shows server validation errors at the field', async () => {
    open('/p/atlas/monitors');
    await screen.findByText('nightly-report');

    type('Slug', 'Bad Slug');
    type('Cron expression', '0 2 * * *');
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    const slugError = await screen.findByText('slug must match [a-z0-9][a-z0-9._-]{0,99}');
    const slug = screen.getByLabelText('Slug');
    expect(slug.getAttribute('aria-invalid')).toBe('true');
    expect(slug.getAttribute('aria-describedby')).toBe(slugError.id);
    expect(mockState.monitors).toHaveLength(5);

    type('Slug', 'db-backup');
    type('Time zone', 'Mars/Olympus');
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    await screen.findByText(/schedule: unknown time zone "Mars\/Olympus"/);
    expect(screen.getByLabelText('Time zone').getAttribute('aria-invalid')).toBe('true');
    expect(screen.getByLabelText('Slug').getAttribute('aria-invalid')).toBeNull();

    type('Time zone', 'Europe/Istanbul');
    type('Grace period (seconds)', '120');
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    const done = await screen.findByText('Monitor db-backup created.');
    await waitFor(() => expect(document.activeElement).toBe(done));
    expect(mockState.monitors.find((m) => m.slug === 'db-backup')).toMatchObject({
      schedule: { cron: '0 2 * * *', timezone: 'Europe/Istanbul', grace_seconds: 120, max_runtime_seconds: 1800 }, enabled: true, state: 'pending',
    });
    const row = within(await waitFor(() => rowOf('db-backup')));
    expect(row.getByText('Pending')).toBeTruthy();
    expect(row.getByText('grace 2 min · max runtime 30 min')).toBeTruthy();
    expect((screen.getByLabelText('Slug') as HTMLInputElement).value).toBe('');
  });

  it('declares an interval monitor and reports a bad interval at its field', async () => {
    open('/p/atlas/monitors');
    await screen.findByText('nightly-report');
    type('Slug', 'queue-sweep');
    fireEvent.click(screen.getByLabelText('At a fixed interval'));
    type('Every (seconds)', '0');
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    await screen.findByText('schedule: every_seconds must be an integer between 1 and 31622400');
    expect(screen.getByLabelText('Every (seconds)').getAttribute('aria-invalid')).toBe('true');
    type('Every (seconds)', '90');
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    await screen.findByText('Monitor queue-sweep created.');
    expect(within(await waitFor(() => rowOf('queue-sweep'))).getByText('every 90 s')).toBeTruthy();
  });

  it('edits an existing monitor through the same form', async () => {
    open('/p/atlas/monitors');
    fireEvent.click(await screen.findByRole('button', { name: 'Edit monitor legacy-export' }));
    const slug = screen.getByLabelText('Slug') as HTMLInputElement;
    expect(slug.value).toBe('legacy-export');
    expect(document.activeElement).toBe(slug);
    expect((screen.getByLabelText('Cron expression') as HTMLInputElement).value).toBe('30 1 * * 1');
    expect((screen.getByLabelText('Enabled') as HTMLInputElement).checked).toBe(false);
    fireEvent.click(screen.getByLabelText('Enabled'));
    fireEvent.click(screen.getByRole('button', { name: 'Save monitor' }));
    await screen.findByText('Monitor legacy-export updated.');
    await screen.findByText(/the monitor starts over \(pending\)/);
    await waitFor(() => expect(within(rowOf('legacy-export')).getByText('Pending')).toBeTruthy());
  });

  it('deletes only after confirmation and keeps focus in a sensible place', async () => {
    open('/p/atlas/monitors');
    const trigger = await screen.findByRole('button', { name: 'Delete monitor billing-sync' });
    fireEvent.click(trigger);
    const question = screen.getByRole('group', { name: 'Confirm deleting monitor billing-sync' });
    expect(document.activeElement).toBe(within(question).getByRole('button', { name: 'Cancel' }));
    fireEvent.click(within(question).getByRole('button', { name: 'Cancel' }));
    expect(mockState.monitors).toHaveLength(5);
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Delete monitor billing-sync' }));

    fireEvent.click(screen.getByRole('button', { name: 'Delete monitor billing-sync' }));
    fireEvent.click(screen.getByRole('button', { name: 'Delete monitor' }));
    const done = await screen.findByText('Monitor billing-sync deleted.');
    await waitFor(() => expect(document.activeElement).toBe(done));
    await waitFor(() => expect(screen.queryByText('every 5 min')).toBeNull());
    expect(mockState.monitors.map((m) => m.slug)).not.toContain('billing-sync');
    expect(screen.getByText(/A check-in that carries a schedule re-creates the monitor/)).toBeTruthy();
  });

  it('a read-only role sees the list without the form or the delete buttons', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/monitors');
    await screen.findByText('nightly-report');
    expect(screen.queryByRole('button', { name: 'Save monitor' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Delete monitor/ })).toBeNull();
    expect(screen.getByText(/Your role is read-only/)).toBeTruthy();
  });
});

describe('alert rules', () => {
  it('lists trigger, channel, masked target, enabled state and delivery counts, and no secret', async () => {
    const { container } = open('/p/atlas/alerts');
    await heading('Alert rules');
    await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(5));

    const hook = within(rowOf('New issues to the on-call hook'));
    expect(hook.getByText('New issue')).toBeTruthy();
    expect(hook.getByText('Webhook')).toBeTruthy();
    expect(hook.getByText('hooks.atlas.example')).toBeTruthy();
    expect(hook.getByText('URL path is hidden')).toBeTruthy();
    expect(hook.getByText('Enabled')).toBeTruthy();
    expect(hook.getByText('3 sent, 1 gave up')).toBeTruthy();

    const slack = within(rowOf('Regressions to #mobile'));
    expect(slack.getByText('Slack')).toBeTruthy();
    expect(slack.getByText('hooks.slack.com')).toBeTruthy();
    expect(rowOf('Regressions to #mobile').textContent).toContain('level warning and above · environment production · cooldown 15 min');

    const mail = within(rowOf('Job incidents to ops'));
    expect(mail.getByText('Monitor incident')).toBeTruthy();
    expect(mail.getByText('E-mail')).toBeTruthy();
    expect(mail.getByText('d***@atlas.example, o***@atlas.example')).toBeTruthy();

    const old = within(rowOf('Old pager hook'));
    expect(old.getByText('Disabled')).toBeTruthy();
    expect(old.getByText('none yet')).toBeTruthy();

    const text = container.textContent ?? '';
    expect(text).not.toContain('whsec_');
    expect(text).not.toContain('7f3a91c2d4');
    expect(text).not.toContain('deniz@atlas.example, ops@');
  });

  it('opens the deliveries of a rule and returns focus when closed', async () => {
    open('/p/atlas/alerts');
    const toggle = await screen.findByRole('button', { name: 'Deliveries of New issues to the on-call hook' });
    fireEvent.click(toggle);
    const panel = await screen.findByRole('region', { name: 'Deliveries of New issues to the on-call hook' });
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(document.activeElement).toBe(panel);
    await waitFor(() => expect(within(panel).getAllByRole('row')).toHaveLength(5));
    const dead = within(within(panel).getByText('Gave up').closest('tr')!);
    expect(dead.getByText('5')).toBeTruthy();
    expect(dead.getByText('500')).toBeTruthy();
    expect(dead.getByText('endpoint answered HTTP 500')).toBeTruthy();
    expect(dead.getByText('not sent')).toBeTruthy();
    expect(within(panel).getAllByText('Sent')).toHaveLength(4); // 3 badges + the column header

    fireEvent.click(within(panel).getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('region', { name: /^Deliveries of/ })).toBeNull();
    expect(document.activeElement).toBe(toggle);

    fireEvent.click(screen.getByRole('button', { name: 'Deliveries of Old pager hook' }));
    await heading('No deliveries yet', 2);
  });

  it('creates a webhook rule and shows its signing secret exactly once', async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { container, unmount } = open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');

    type('Name', 'Fatal errors to the pager');
    type('Webhook URL', 'https://pager.example.com/hooks/argus?token=abc');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));

    const once = await screen.findByRole('region', { name: 'Signing secret, shown once' });
    const stored = mockState.alertRules.find((r) => r.name === 'Fatal errors to the pager')!;
    expect(stored).toMatchObject({ channel: 'webhook', trigger: 'new_issue', webhook_url: 'https://pager.example.com/hooks/argus?token=abc', min_level: 'error', cooldown_secs: 3600 });
    const secret = within(once).getByTestId('signing-secret').textContent!;
    expect(secret).toMatch(/^whsec_[0-9a-f]{64}$/);
    expect(secret).toBe(stored.signing_secret);
    expect(within(once).getByText(/This is the only time the secret is shown/)).toBeTruthy();
    expect(document.activeElement).toBe(once);

    fireEvent.click(within(once).getByRole('button', { name: 'Copy secret' }));
    await screen.findByText('Copied to the clipboard.');
    expect(writeText).toHaveBeenCalledWith(secret);

    // the list has the rule, with the host only
    const row = within(await waitFor(() => rowOf('Fatal errors to the pager')));
    expect(row.getByText('pager.example.com')).toBeTruthy();
    expect(screen.getByText('Alert rule Fatal errors to the pager created.')).toBeTruthy();

    fireEvent.click(within(once).getByRole('button', { name: 'I have stored it' }));
    expect(screen.queryByRole('region', { name: 'Signing secret, shown once' })).toBeNull();
    expect(container.textContent).not.toContain('whsec_');
    expect(container.textContent).not.toContain('token=abc');

    // and it does not come back: reads never return it
    unmount();
    const again = open('/p/atlas/alerts');
    await screen.findByText('Fatal errors to the pager');
    expect(again.container.textContent).not.toContain('whsec_');
  });

  it('says so when the clipboard is not available', async () => {
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: () => Promise.reject(new Error('denied')) }, configurable: true });
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'Hook');
    type('Webhook URL', 'https://example.com/hook');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Copy secret' }));
    await screen.findByText(/The browser refused clipboard access/);
    expect(screen.getByTestId('signing-secret').textContent).toMatch(/^whsec_/);
  });

  it('creates a Slack rule without a secret', async () => {
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'Monitor incidents to #ops');
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'monitor' } });
    fireEvent.change(screen.getByLabelText('Channel'), { target: { value: 'slack' } });
    type('Slack webhook URL', 'https://hooks.slack.com/services/T1/B1/xyz');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    const done = await screen.findByText('Alert rule Monitor incidents to #ops created.');
    await waitFor(() => expect(document.activeElement).toBe(done));
    expect(screen.queryByRole('region', { name: 'Signing secret, shown once' })).toBeNull();
    expect(screen.getByText(/Delivery is at-least-once/)).toBeTruthy();
    expect(mockState.alertRules.at(-1)).toMatchObject({ channel: 'slack', trigger: 'monitor', signing_secret: null });
  });

  it('shows server validation errors at the field', async () => {
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'Plain http');
    type('Webhook URL', 'http://example.com/hook');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByText('webhook_url must be an https:// URL without credentials');
    expect(screen.getByLabelText('Webhook URL').getAttribute('aria-invalid')).toBe('true');
    expect(mockState.alertRules).toHaveLength(4);

    fireEvent.change(screen.getByLabelText('Channel'), { target: { value: 'email' } });
    type('E-mail recipients', 'oncall@example.com, not-an-address');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByText('email_to contains an invalid address');
    type('E-mail recipients', 'oncall@example.com\nteam@example.com');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await screen.findByText('Alert rule Plain http created.');
    expect(mockState.alertRules.at(-1)).toMatchObject({ channel: 'email', email_to: ['oncall@example.com', 'team@example.com'], webhook_url: null });
    expect(within(await waitFor(() => rowOf('Plain http'))).getByText('o***@example.com, t***@example.com')).toBeTruthy();
  });

  it('says that e-mail is not set up on the server instead of a generic error', async () => {
    resetMock({ emailEnabled: false });
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    type('Name', 'Mail me');
    fireEvent.change(screen.getByLabelText('Channel'), { target: { value: 'email' } });
    type('E-mail recipients', 'oncall@example.com');
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toMatch(/E-mail is not set up on this server\. The rule was not created\./);
    expect(alert.textContent).toMatch(/ARGUS_SMTP_HOST/);
    expect(mockState.alertRules).toHaveLength(4);
    // the draft is kept, and switching channel clears the message
    expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('Mail me');
    fireEvent.change(screen.getByLabelText('Channel'), { target: { value: 'slack' } });
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('deletes a rule only after confirmation', async () => {
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'Delete alert rule Regressions to #mobile' }));
    const question = screen.getByRole('group', { name: 'Confirm deleting alert rule Regressions to #mobile' });
    expect(within(question).getByText(/its delivery history is removed/)).toBeTruthy();
    expect(mockState.alertRules).toHaveLength(4);
    fireEvent.click(within(question).getByRole('button', { name: 'Delete rule' }));
    const done = await screen.findByText('Alert rule Regressions to #mobile deleted.');
    await waitFor(() => expect(document.activeElement).toBe(done));
    await waitFor(() => expect(screen.queryByText('hooks.slack.com')).toBeNull());
    expect(mockState.alertRules.map((r) => r.id)).not.toContain(RULE.slack);
  });

  it('reports a refused delete in place', async () => {
    open('/p/atlas/alerts');
    fireEvent.click(await screen.findByRole('button', { name: 'Delete alert rule Old pager hook' }));
    mockState.canWrite = false;
    fireEvent.click(screen.getByRole('button', { name: 'Delete rule' }));
    expect((await screen.findByRole('alert')).textContent).toBe('You cannot delete this rule: viewer role cannot modify data.');
    expect(mockState.alertRules).toHaveLength(4);
  });

  it('shows an empty state, an error state and a read-only view', async () => {
    const empty = open('/p/atlas-backoffice/alerts');
    await heading('No alert rules yet', 2);
    empty.unmount();
    failGets('/alert-rules');
    const failed = open('/p/atlas/alerts');
    await heading('The server is temporarily unavailable', 2);
    failed.unmount();

    setTransport(mockFetch);
    resetMock({ canWrite: false });
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    expect(screen.queryByRole('button', { name: 'Create rule' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Delete alert rule/ })).toBeNull();
    expect(screen.getAllByRole('button', { name: /^Deliveries of/ })).toHaveLength(4);
  });
});
