// The G15 screens against recorded answers of a real, seeded server (src/mock/recorded/shop.json): the
// investigation screen, the causal graph's proven / inferred / nearby links, flows, release verdicts, data
// intake, processing, alert editing and test messages, and the empty, missing, expired and forbidden states.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { describe, expect, it } from 'vitest';
import { Root } from '../App';
import { mockState, resetMock } from '../mock/handler';
import { g15State, recorded } from '../mock/g15';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const heading = (name: string | RegExp, level = 1) => screen.findByRole('heading', { level, name });

describe('investigation screen', () => {
  it('puts impact, what was found, the causal chain, the stack, what is missing, changes and the fix on one page', async () => {
    open('/p/atlas/issues/412'); // stands in for the recorded ApiError (a browser error caused by a server error)
    await heading(/Cannot read properties of undefined/);
    const found = await screen.findByRole('region', { name: 'What Argus found' });
    await within(found).findByText('Caused by');
    expect(within(found).getByText(/#4 OfferLimitError/)).toBeTruthy();
    expect(within(found).getAllByText('Proven').length).toBeGreaterThan(0);
    await within(found).findByText('Failing dependency');
    await within(found).findByText('Feature flag');
    await within(found).findByText('Evidence');

    const nav = screen.getByRole('navigation', { name: 'On this page' });
    expect(within(nav).getAllByRole('link').map((a) => a.getAttribute('href'))).toEqual(['#causal', '#stack', '#coverage', '#dependencies', '#commits', '#fix']);

    const causal = await screen.findByRole('region', { name: 'How it happened' });
    const chain = await within(causal).findByRole('list', { name: 'Causal chain, earliest linked failure first' });
    expect(within(chain).getByText('Earliest linked failure')).toBeTruthy();
    expect(within(chain).getByText('This error')).toBeTruthy();
    const links = chain.querySelectorAll('.chain-link');
    expect(links.length).toBeGreaterThan(0);
    for (const l of links) expect(l.getAttribute('data-strength')).toBe('proven');

    await screen.findByTestId('event-view');
    const missing = screen.getByRole('region', { name: 'What is missing' });
    await within(missing).findByText('Much evidence missing');
    expect(within(missing).getByText('Readable stack')).toBeTruthy();
    expect(screen.getByRole('region', { name: 'Recent changes and owners' })).toBeTruthy();
    expect(screen.getByRole('region', { name: 'Fix and verification' })).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Download handoff (Markdown)' }).getAttribute('href')).toMatch(/\/handoff\?format=markdown$/);
  });

  it('draws an inferred link dashed and says why, apart from proven ones', async () => {
    open('/p/atlas/issues/342'); // the recorded RangeError: its server side ended ok with a handled error
    await heading(/ANR/);
    const chain = await screen.findByRole('list', { name: 'Causal chain, earliest linked failure first' });
    const strengths = [...chain.querySelectorAll('.chain-link')].map((l) => l.getAttribute('data-strength'));
    expect(strengths).toContain('inferred');
    expect(strengths).toContain('proven');
    expect(within(chain).getByLabelText(/^Inferred link: caused, linked by ids, but the step in between/)).toBeTruthy();
    const found = screen.getByRole('region', { name: 'What Argus found' });
    await within(found).findByText(/#1 CacheTimeoutError/);
    expect(within(found).getAllByText('Inferred').length).toBeGreaterThan(0);
    // the legend explains all three line styles
    const legend = screen.getByRole('list', { name: 'How sure a link is' });
    expect(within(legend).getAllByRole('listitem')).toHaveLength(3);
  });

  it('shows the suspect commit, the owner and records a fix', async () => {
    open('/p/atlas/issues/409'); // the recorded OfferLimitError, with a line-overlap suspect
    await heading(/undefined is not a function/);
    const commits = await screen.findByRole('region', { name: 'Recent changes and owners' });
    await within(commits).findByText('Lower the offer limit for new listings');
    expect(within(commits).getByText('Changed the failing line')).toBeTruthy();
    expect(within(commits).getAllByText(/@shop\/payments/).length).toBeGreaterThan(0);
    const fix = screen.getByRole('region', { name: 'Fix and verification' });
    await within(fix).findByText(/No fix has been recorded/);
    fireEvent.change(within(fix).getByLabelText('Pull request link'), { target: { value: 'https://git.example.com/shop/api/pull/77' } });
    fireEvent.click(within(fix).getByRole('button', { name: 'Record fix' }));
    await within(fix).findByText('https://git.example.com/shop/api/pull/77 open → not merged yet');
    expect(within(fix).getByText('Change proposed')).toBeTruthy();
  });

  it('shows fix verification of a resolved issue', async () => {
    open('/p/atlas/issues/391');
    await heading(/Fragment not attached/);
    const fix = await screen.findByRole('region', { name: 'Fix and verification' });
    expect((await within(fix).findAllByText('Waiting for enough traffic')).length).toBeGreaterThan(0);
    expect(within(fix).getByRole('img', { name: /of 300 events seen since the fix/ })).toBeTruthy();
  });

  it('a viewer sees the evidence but no fix form', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/issues/409');
    const fix = await screen.findByRole('region', { name: 'Fix and verification' });
    await within(fix).findByText(/No fix has been recorded/);
    expect(within(fix).queryByRole('button', { name: 'Record fix' })).toBeNull();
  });
});

describe('reproduction block', () => {
  it('shows a reproduction only when a run reproduced the failure, with its proof, and lets an admin queue a run for an allowed origin', async () => {
    resetMock();
    g15State.reproStatus = 'reproduced';
    open('/p/atlas/issues/409');
    const hand = await screen.findByRole('region', { name: 'Hand over' });
    expect((await within(hand).findAllByText('Reproduced')).length).toBeGreaterThan(0);
    expect(within(hand).getByText(/Proof: An observed failure has this issue's fingerprint/)).toBeTruthy();
    expect(within(hand).getByRole('button', { name: 'argus-repro-412.spec.mjs' })).toBeTruthy();
    fireEvent.click(within(hand).getByRole('button', { name: 'Queue the run' }));
    await within(hand).findByText(/Queued: a runner with a fix key picks it up/);
  });

  it('never calls a run that did not reproduce the failure a reproduction, and a viewer cannot queue one', async () => {
    resetMock({ canWrite: false });
    g15State.reproStatus = 'passed';
    open('/p/atlas/issues/409');
    const hand = await screen.findByRole('region', { name: 'Hand over' });
    expect((await within(hand).findAllByText('Not reproduced — passed')).length).toBeGreaterThan(0);
    expect(within(hand).queryByText('Reproduced')).toBeNull();
    expect(within(hand).queryByRole('button', { name: 'Queue the run' })).toBeNull();
  });
});

describe('flows', () => {
  it('lists flows with health and opens one with runs that did not finish and their last step', async () => {
    open('/p/atlas/flows');
    await heading('Flows');
    expect(await screen.findByText('Worse than before')).toBeTruthy();
    fireEvent.click(screen.getByRole('link', { name: 'checkout' }));
    await heading('checkout');
    const stuck = screen.getByRole('region', { name: 'Runs that did not finish' });
    expect(within(stuck).getAllByText('checkout.payment_opened').length).toBeGreaterThan(0);
    expect(within(stuck).getAllByText('CARD_DECLINED').length).toBeGreaterThan(0);
  });

  it('says why a run counts as abandoned and lets an admin set the timeout', async () => {
    open('/p/atlas/flows/checkout');
    await heading('checkout');
    const panel = screen.getByRole('region', { name: 'When a run counts as abandoned' });
    fireEvent.change(within(panel).getByLabelText('Timeout in seconds'), { target: { value: '90' } });
    fireEvent.click(within(panel).getByRole('button', { name: 'Set for this flow' }));
    await within(panel).findByText(/90 s: set for this flow by a project admin/);
    fireEvent.click(within(panel).getByRole('button', { name: 'Use the derived value' }));
    await waitFor(() => expect(within(panel).queryByRole('button', { name: 'Use the derived value' })).toBeNull());
  });

  it('explains an empty project', async () => {
    open('/p/atlas-backoffice/flows');
    await screen.findByText('No flows yet');
  });

  it('a flow that does not exist is a not-found screen', async () => {
    open('/p/atlas/flows/nope');
    await heading('This flow was not found', 2);
  });
});

describe('releases', () => {
  it('a release page shows what it broke, flows compared with the release before, fixes and commits', async () => {
    open('/p/atlas/releases/r/web%403.1.0');
    await heading('web@3.1.0');
    await screen.findByText('New in this release');
    expect(screen.getByText(/#5 ApiError/)).toBeTruthy();
    const flows = screen.getByRole('region', { name: 'Flows in this release' });
    await within(flows).findByText('offer.submit');
    expect(within(flows).getByText('Worse')).toBeTruthy();
  });

  it('an outage is shown as an incident, not as this release\'s regression', async () => {
    open('/p/atlas/releases/r/web%403.1.0%2Boutage');
    const health = (await screen.findAllByRole('status', { name: 'Release health' }))[0]!;
    expect(within(health).getByText('Incident, not this release')).toBeTruthy();
    expect(within(health).getByText(/an outage or a dependency, not this release/)).toBeTruthy();
  });

  it('the release list carries fix verification', async () => {
    open('/p/atlas/releases');
    await heading('Releases');
    const fixes = await screen.findByRole('region', { name: 'Are the fixes holding?' });
    await within(fixes).findByText(/ConnectionTerminatedError/);
    expect(within(fixes).getByText('Waiting for enough traffic')).toBeTruthy();
  });
});

describe('data intake', () => {
  it('shows the setup check with problems first, drops and saves limits with CSRF', async () => {
    open('/p/atlas/intake');
    await heading('Data intake');
    await screen.findByText('Problems found');
    const items = document.querySelectorAll('.check-list > li');
    expect(items[0]!.textContent).toMatch(/Problem/);
    const drops = screen.getByRole('region', { name: 'Events left out' });
    expect((await within(drops).findAllByText('80')).length).toBeGreaterThan(0);
    const limits = screen.getByRole('region', { name: 'Limits and sampling' });
    const errors = await within(limits).findByLabelText('Errors per minute at most');
    fireEvent.change(errors, { target: { value: '600' } });
    fireEvent.click(within(limits).getByRole('button', { name: 'Save limits' }));
    await within(limits).findByText(/Saved\. It applies on every server within 30 seconds\./);
    expect(g15State.ingest).toMatchObject({ max_errors_per_minute: 600, max_events_per_minute: 20000, sample_rates: { navigation: 0.5 } });
  });

  it('shows the hours a flood cap held errors back, the artifact storage against its quota, and saves both settings', async () => {
    open('/p/atlas/intake');
    await heading('Data intake');
    const flood = screen.getByRole('region', { name: 'Flood caps' });
    await within(flood).findByText('Cap reached');
    expect(flood.textContent).toMatch(/30 errors stored without opening an issue/);
    expect(flood.textContent).toMatch(/by user acct-7731/);
    const storage = screen.getByRole('region', { name: 'Artifact storage' });
    await within(storage).findByText('Nearly full');
    expect(storage.textContent).toMatch(/android-1\.0\.0-1-5c6ad48d9e22400ea9bdd669a38ed4ad/);
    const limits = screen.getByRole('region', { name: 'Limits and sampling' });
    fireEvent.change(await within(limits).findByLabelText('New issues per hour (one user)'), { target: { value: '20' } });
    fireEvent.change(within(limits).getByLabelText('Artifact storage quota (GiB)'), { target: { value: '40' } });
    fireEvent.click(within(limits).getByRole('button', { name: 'Save limits' }));
    await within(limits).findByText(/Saved\./);
    expect(g15State.ingest).toMatchObject({ flood: { subject_new_issues_per_hour: 20 }, artifact_storage: { quota_bytes: 40 * 1024 ** 3 }, max_events_per_minute: 20000 });
  });

  it('a viewer sees the limits read-only', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/intake');
    await screen.findByText('Your role can see these settings but not change them.');
    expect((screen.getByLabelText('Errors per minute at most') as HTMLInputElement).disabled).toBe(true);
  });
});

describe('processing', () => {
  it('shows this project\'s alarms, job metrics and re-runs a dead job', async () => {
    open('/p/atlas/processing');
    await heading('Processing');
    await screen.findByText(/alert lane: \d+ of \d+ attempts failed/);
    expect(screen.getByText('What this page does not cover')).toBeTruthy();
    await screen.findByText('Sending alerts');
    fireEvent.click(screen.getByRole('button', { name: 'By job' }));
    await screen.findByText('deliver_alert');
    fireEvent.click(await screen.findByRole('button', { name: 'Run again' }));
    await screen.findByText('Job 4711 is queued again.');
    await screen.findByText('Nothing gave up');
  });

  it('tells a viewer the page is for administrators instead of an error code', async () => {
    resetMock({ canWrite: false });
    open('/p/atlas/processing');
    await heading('Only for project administrators', 2);
  });
});

describe('alert rules: edit and test', () => {
  it('edits a rule in place and sends a test message whose outcome is in the deliveries', async () => {
    open('/p/atlas/alerts');
    await heading('Alert rules');
    fireEvent.click(await screen.findByRole('button', { name: 'Edit New issues to the on-call hook' }));
    const form = await screen.findByRole('region', { name: 'Edit New issues to the on-call hook' });
    fireEvent.change(within(form).getByLabelText('Name'), { target: { value: 'New issues to on-call' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Save changes' }));
    await screen.findByText('Alert rule New issues to on-call saved.');
    expect(mockState.alertRules[0]!.name).toBe('New issues to on-call');

    fireEvent.click(await screen.findByRole('button',{ name: 'Send a test message for New issues to on-call' }));
    await screen.findByText(/Test message of New issues to on-call queued/);
    const deliveries = await screen.findByRole('region', { name: 'Deliveries of New issues to on-call' });
    await within(deliveries).findByText('Test message');
    expect(within(deliveries).getByText('test, no issue')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Send a test message for New issues to on-call' }));
    await screen.findByText(/was sent less than a minute ago/);
  });

  it('a disabled rule cannot be tested', async () => {
    open('/p/atlas/alerts');
    const button = await screen.findByRole('button', { name: 'Send a test message for Old pager hook' });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });
});

describe('recorded answers', () => {
  it('are real server answers with the envelope', () => {
    for (const name of ['causal-graph_api', 'coverage_api', 'flows', 'diagnose', 'alarms', 'settings_ingest']) {
      const e = recorded(name)!;
      expect(e.schema_version).toBe(1);
      expect(Array.isArray(e.warnings)).toBe(true);
    }
  });
});

describe('expired and missing data', () => {
  it('an issue whose events have expired explains that counts are kept', async () => {
    open('/p/atlas/issues/421'); // a monitor issue: no error event is retained
    await heading(/mail-digest/);
    expect((await screen.findAllByText(/Every occurrence of this issue has expired under retention/)).length).toBeGreaterThan(0);
  });

  it('a session that expired is a not-found screen that names retention', async () => {
    open('/p/atlas/sessions/0193b2c4-ffff-7000-8000-000000000000');
    await waitFor(() => expect(screen.getByRole('alert').textContent).toMatch(/retention/));
  });
});
