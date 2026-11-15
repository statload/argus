// The release monitoring check on the dashboard (docs/adr/0038): the release page per app (every state,
// every part not proven with its reason, since and fix, proven parts collapsed), "Data intake" for the live
// releases, the admin-only line in the Today header, the alert trigger, and the empty / error / loading
// states. The layout at 390 px is checked for real by scripts/dashboard-check/shots.mjs (no horizontal
// scroll); here only that nothing is hidden or fixed wider than the screen.

import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { afterEach, describe, expect, it } from 'vitest';
import { Root } from '../App';
import type { MonitoringPartId, ReleaseMonitoring } from '../api/monitoring';
import { monitoringRows } from '../api/monitoring';
import { REL } from '../mock/fixtures';
import { setTransport } from '../api/client';
import { mockFetch, mockState, resetMock } from '../mock/handler';
import { MISSING, allMissingApp, monitoringFixture, monitoringMock } from '../mock/monitoring';
import { PART_LABEL, liveFor } from '../lib/monitoring';
import recordedRaw from '../mock/recorded/monitoring.json?raw';

function open(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Root />
    </MemoryRouter>,
  );
}
const release = (r: string) => `/p/atlas/releases/r/${encodeURIComponent(r)}`;
const app = (name: string) => screen.findByRole('region', { name });
/** Records every answered `GET …/monitoring` (status), then answers from the mock. */
function recordMonitoringAnswers(): number[] {
  const seen: number[] = [];
  setTransport(async (input, init) => {
    const res = await mockFetch(input, init);
    if (/\/projects\/[^/]+\/monitoring$/.test(new URL(input, 'http://argus.mock').pathname)) seen.push(res.status);
    return res;
  });
  return seen;
}
const part = (root: HTMLElement, id: string) => root.querySelector(`[data-part="${id}"]`) as HTMLElement | null;

afterEach(() => {
  try { localStorage.clear(); } catch { /* no storage */ }
});

describe('release page: the monitoring check per app', () => {
  it('shows a not proven app with every open part (what, since, what to do) and the proven ones collapsed', async () => {
    open(release(REL.mobile));
    await screen.findByRole('heading', { name: 'Does Argus receive this release’s errors?' });
    const ios = await app('Monitoring of ios production');
    expect(within(ios).getByText('Not proven')).toBeTruthy();
    expect(within(ios).getByText(/the SDK reports that it is off/)).toBeTruthy();
    expect(within(ios).getByText(/live for 40 minutes/)).toBeTruthy();
    const openParts = [...ios.querySelectorAll('[data-part]')].map((e) => e.getAttribute('data-part'));
    // Missing first, then what is not known yet (not proof either).
    expect(openParts).toEqual(['sdk_health', 'symbols', 'not_silenced', 'canary', 'expected_kinds']);
    const sdk = part(ios, 'sdk_health')!;
    expect(within(sdk).getByText('Missing')).toBeTruthy();
    expect(within(sdk).getByText(PART_LABEL.sdk_health!)).toBeTruthy();
    expect(within(sdk).getByText(/reports that it is switched off/)).toBeTruthy();
    expect(within(sdk).getByText(/Since/)).toBeTruthy();
    expect(within(sdk).getByText(/What to do: Ask a developer to check that the SDK is started/)).toBeTruthy();
    expect(within(part(ios, 'expected_kinds')!).getByText('Not known yet')).toBeTruthy();
    // Proven parts are a short list, not-needed parts a sentence.
    expect(within(ios).getByText('1 proven')).toBeTruthy();
    expect(within(ios).getByText(/Not needed for this app: app requests are linked to the backend/)).toBeTruthy();
    const android = await app('Monitoring of android production');
    expect(within(android).getByText('Monitoring proven')).toBeTruthy();
    expect(android.querySelectorAll('[data-part]')).toHaveLength(0);
    expect(within(android).getByText('6 proven')).toBeTruthy();
  });

  it('shows a partly proven app and an app without traffic, never as fine', async () => {
    open(release(REL.web));
    const web = await app('Monitoring of web production');
    expect(within(web).getByText('Partly proven')).toBeTruthy();
    expect([...web.querySelectorAll('[data-part]')].map((e) => e.getAttribute('data-part'))).toEqual(['trace_link', 'expected_kinds', 'canary']);
    expect(within(part(web, 'trace_link')!).getByText(/none of them carries a trace id/)).toBeTruthy();
    expect(within(part(web, 'canary')!).getByText('Not known yet')).toBeTruthy();
    const staging = await app('Monitoring of web staging');
    expect(within(staging).getByText('No traffic yet')).toBeTruthy();
    expect(within(staging).getByText(/no event yet/)).toBeTruthy();
    expect(within(staging).queryByText(/proven$/)).toBeNull();
    expect(within(part(staging, 'events')!).getByText(/No event of this release has arrived/)).toBeTruthy();
  });

  it.each(Object.keys(MISSING) as MonitoringPartId[])('says what is missing for part %s, since when and what to do', async (id) => {
    monitoringMock.releases = [{ schema: 'argus.release_monitoring', schema_version: 1, release: REL.web, apps: [allMissingApp()] }];
    open(release(REL.web));
    const root = await app('Monitoring of web');
    const row = part(root, id)!;
    expect(row).toBeTruthy();
    expect(row.dataset.status).toBe('missing');
    expect(within(row).getByText(PART_LABEL[id]!)).toBeTruthy();
    expect(within(row).getByText(MISSING[id].reason!, { exact: false })).toBeTruthy();
    expect(within(row).getByText(`What to do: ${MISSING[id].fix!}`)).toBeTruthy();
    expect(row.querySelector('time')?.getAttribute('datetime')).toBe(MISSING[id].since);
  });

  it('words a part the server sent without sentences, and shows an unknown status as not proven', async () => {
    monitoringMock.releases = [{ schema: 'argus.release_monitoring', schema_version: 1, release: REL.web, apps: [{
      platform: 'web', environment: null, state: 'not_proven', since: null, live_since: null, summary: 'Not proven.',
      parts: [{ id: 'symbols', status: 'missing', since: null, reason: null, fix: null }, { id: 'future_part', status: 'stale', since: null, reason: null, fix: null }],
    }] }];
    open(release(REL.web));
    const root = await app('Monitoring of web');
    expect(within(part(root, 'symbols')!).getByText(/cannot turn this build’s stack traces into file names/)).toBeTruthy();
    expect(within(part(root, 'symbols')!).getByText(/What to do: Upload the build’s files/)).toBeTruthy();
    const future = part(root, 'future_part')!;
    expect(within(future).getByText('stale')).toBeTruthy();
    expect(within(future).getByText('future part')).toBeTruthy();
  });

  it('says how a proven part was proven: a later release running the build of an earlier one', async () => {
    const note = 'This release runs build `next-01a1df0a`, whose symbols were first uploaded for release `52cd7489`; they resolve its errors.';
    monitoringMock.releases = [{ schema: 'argus.release_monitoring', schema_version: 1, release: REL.web, apps: [{
      platform: 'web', environment: null, state: 'proven', since: null, live_since: null, summary: 'Argus receives this release’s errors and can read where they happen.',
      parts: [{ id: 'events', status: 'proven', since: null, reason: null, fix: null },
              { id: 'symbols', status: 'proven', since: null, reason: note, fix: null, evidence: { same_build_as: [{ artifact_set_id: 'next-01a1df0a', first_uploaded_for_release: '52cd7489' }] } }],
    }] }];
    open(release(REL.web));
    const root = await app('Monitoring of web');
    expect(within(root).getByText('Monitoring proven')).toBeTruthy();
    expect(root.querySelectorAll('[data-part]')).toHaveLength(0);
    const symbols = root.querySelector('[data-proven="symbols"]') as HTMLElement;
    expect(within(symbols).getByText(note)).toBeTruthy();
    expect((root.querySelector('[data-proven="events"]') as HTMLElement).textContent).toBe(PART_LABEL.events);
  });

  it('says "not checked yet" for a release without a check, and for a server without the route', async () => {
    open(release(REL.webPrev));
    await screen.findByText(/Argus checks a release as soon as one of its apps sends an event/);
    expect(screen.queryByText('Monitoring proven')).toBeNull();
    monitoringMock.status = 404;
    open(release(REL.web));
    await screen.findByText(/This server has no monitoring check for this release/);
  });

  it('shows the loading state, then an error with a retry that recovers', async () => {
    let release_: () => void = () => {};
    monitoringMock.hold = new Promise<void>((r) => { release_ = r; });
    monitoringMock.status = 500;
    open(release(REL.mobile));
    await screen.findByText('Loading the monitoring check…');
    release_();
    const alert = await screen.findByText('The server is temporarily unavailable');
    const panel = alert.closest('[role="alert"]') as HTMLElement;
    monitoringMock.status = null;
    monitoringMock.hold = null;
    fireEvent.click(within(panel).getByRole('button', { name: 'Retry' }));
    await app('Monitoring of ios production');
  });

  it('keeps every part on screen at 390 px, nothing fixed wider than the screen', async () => {
    const win = window as unknown as { happyDOM?: { setViewport: (v: { width: number; height: number }) => void } };
    win.happyDOM?.setViewport({ width: 390, height: 844 });
    try {
      open(release(REL.mobile));
      const ios = await app('Monitoring of ios production');
      expect(ios.querySelectorAll('[data-part]')).toHaveLength(5);
      const px = (e: HTMLElement) => Number(/(?:^|;)\s*(?:min-)?width:\s*(\d+)px/.exec(e.getAttribute('style') ?? '')?.[1] ?? 0);
      const wide = [...document.querySelectorAll<HTMLElement>('.monitoring-app [style]')].filter((e) => px(e) > 390);
      expect(wide).toHaveLength(0);
    } finally {
      win.happyDOM?.setViewport({ width: 1024, height: 768 });
    }
  });
});

describe('data intake: the live releases', () => {
  it('lists every app of the live releases with its state and what is not proven, linking to the release', async () => {
    open('/p/atlas/intake');
    const panel = await screen.findByRole('region', { name: /Monitoring of live releases/ });
    await within(panel).findByText('3 of 5 apps not proven');
    const rows = [...panel.querySelectorAll('li[data-state]')].map((r) => r.getAttribute('data-state'));
    expect(rows).toEqual(['not_proven', 'proven', 'partly', 'no_traffic', 'proven']);
    const first = panel.querySelector('li[data-state="not_proven"]') as HTMLElement;
    expect(within(first).getByRole('link', { name: REL.mobile }).getAttribute('href')).toBe(`${release(REL.mobile)}#monitoring`);
    expect(first.textContent).toContain('not proven: the Argus SDK in the app reports that it works; stack traces');
    expect(within(panel).getAllByText('Monitoring proven')).toHaveLength(2);
  });

  it('is calm and honest for a project without live releases', async () => {
    open('/p/atlas-backoffice/intake');
    await screen.findByText(/No release is live right now/);
  });

  it('shows an error in place, the rest of the page still works', async () => {
    monitoringMock.status = 500;
    open('/p/atlas/intake');
    const panel = await screen.findByRole('region', { name: /Monitoring of live releases/ });
    await within(panel).findByRole('alert');
    await screen.findByText('Setup check');
  });

  it('reads a flat list answer (apps with their release) the same', () => {
    const grouped = monitoringFixture();
    const flat = { apps: grouped.flatMap((r) => r.apps.map((a) => ({ ...a, release: r.release }))) };
    expect(monitoringRows(flat)).toEqual(monitoringRows({ releases: grouped }));
    expect(monitoringRows(null)).toEqual([]);
  });
});

describe('today header: a release live without proof (admins only)', () => {
  it('says which release, for how long, and what is missing, linking to the release page', async () => {
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    const line = await within(today).findByText(/has been live for 40 minutes with traffic, but Argus has not proven it receives its errors/);
    expect(line.textContent).toBe(`Release ${REL.mobile} (ios, production) has been live for 40 minutes with traffic, but Argus has not proven it receives its errors: The Argus SDK in this release reports that it is switched off.`);
    expect(within(line).getByRole('link', { name: REL.mobile }).getAttribute('href')).toBe(`${release(REL.mobile)}#monitoring`);
    // The partly proven web release is the second one: counted, on Data intake.
    expect(within(today).getByRole('link', { name: '1 more on Data intake' })).toBeTruthy();
  });

  it('names a not proven release before a partly proven one, whatever the server order', async () => {
    monitoringMock.releases = [...monitoringFixture()].reverse();
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    const line = await within(today).findByText(/has been live for/);
    expect(line.textContent).toMatch(new RegExp(`^Release ${REL.mobile.replace(/[.+]/g, '\\$&')} \\(ios, production\\) has been live for 40 minutes`));
  });

  it('says "only partly proven" when only some proof is missing', async () => {
    monitoringMock.releases = monitoringFixture().filter((r) => r.release === REL.web);
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    const line = await within(today).findByText(/has been live for 2 days with traffic, but Argus has only partly proven that its monitoring works: Requests from the app reach the backend/);
    expect(line).toBeTruthy();
    expect(within(today).queryByText(/more on Data intake/)).toBeNull();
  });

  it('shows nothing to a viewer', async () => {
    resetMock({ canWrite: false });
    const answered = recordMonitoringAnswers();
    open('/p/atlas/issues');
    const today = await screen.findByRole('region', { name: 'Today' });
    await within(today).findByText('2 issues became urgent');
    expect(within(today).queryByLabelText('Release monitoring')).toBeNull();
    // A viewer's dashboard does not even ask.
    expect(answered).toHaveLength(0);
  });

  it('shows nothing when everything live is proven, when nothing is live, or when the check fails', async () => {
    const provenOnly = (): ReleaseMonitoring[] => monitoringFixture().map((r) => ({ ...r, apps: r.apps.filter((a) => a.state === 'proven' || a.state === 'no_traffic') }));
    for (const setup of [() => { monitoringMock.releases = provenOnly(); }, () => { monitoringMock.releases = []; }, () => { monitoringMock.status = 500; }]) {
      resetMock();
      localStorage.clear();
      setup();
      const answered = recordMonitoringAnswers();
      const view = open('/p/atlas/issues');
      const today = await screen.findByRole('region', { name: 'Today' });
      await within(today).findByText('2 issues became urgent');
      // The check was read and answered before the line's absence counts.
      await waitFor(() => expect(answered.length).toBeGreaterThan(0));
      await waitFor(() => expect(within(today).queryByLabelText('Release monitoring')).toBeNull());
      expect(within(today).queryByRole('alert')).toBeNull();
      view.unmount();
    }
  });

  it('measures how long a release has been live in words', () => {
    const now = Date.parse('2026-11-14T12:00:00Z');
    expect(liveFor('2026-11-14T11:20:00Z', now)).toBe('40 minutes');
    expect(liveFor('2026-11-14T11:59:00Z', now)).toBe('1 minute');
    expect(liveFor('2026-11-14T11:59:40Z', now)).toBe('less than a minute');
    expect(liveFor('2026-11-14T07:00:00Z', now)).toBe('5 hours');
    expect(liveFor('2026-11-11T12:00:00Z', now)).toBe('3 days');
    expect(liveFor(null, now)).toBeNull();
  });
});

describe('alert rule: monitoring of a release is not proven', () => {
  it('can be chosen, is explained in one sentence, and has no level or priority filter', async () => {
    open('/p/atlas/alerts');
    await screen.findByText('Old pager hook');
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Unproven releases' } });
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'monitoring_unproven' } });
    expect(screen.getByText('A release has been live with traffic, but Argus has not proven it receives its errors: announced once per release and app')).toBeTruthy();
    expect(screen.queryByLabelText('Minimum level')).toBeNull();
    expect(screen.queryByLabelText('Only for priority at least')).toBeNull();
    fireEvent.change(screen.getByLabelText('Webhook URL'), { target: { value: 'https://hooks.atlas.example/releases' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create rule' }));
    await waitFor(() => expect(mockState.alertRules.some((r) => r.name === 'Unproven releases')).toBe(true));
    const rule = mockState.alertRules.find((r) => r.name === 'Unproven releases')!;
    expect(rule.trigger).toBe('monitoring_unproven');
    expect(rule.min_priority ?? null).toBeNull();
    const row = (await screen.findByText('Unproven releases')).closest('tr')!;
    expect(within(row).getByText('Monitoring of a release is not proven')).toBeTruthy();
    expect(row.textContent).not.toContain('level error and above');
  });
});

// The real server's answers (scripts/dashboard-check/record.py --monitoring-only against the seeded shop
// project): the screens read exactly what crates/server/src/monitoring sends.
describe('recorded answers of the real server', () => {
  type Rec = { data: { apps: Array<{ release?: string; state: string; parts: Array<{ id: string; status: string }> }> } };
  const recorded = JSON.parse(recordedRaw) as Record<string, Rec>;
  function serveRecorded() {
    setTransport(async (input, init) => {
      const path = new URL(input, 'http://argus.mock').pathname.replace(/^\/api\/v1\/projects\/atlas/, '');
      const rel = /^\/releases\/([^/]+)\/monitoring$/.exec(path);
      const hit = path === '/monitoring' ? recorded.monitoring : rel ? recorded[`monitoring_${decodeURIComponent(rel[1]!)}`] : undefined;
      return hit ? new Response(JSON.stringify(hit), { status: 200, headers: { 'Content-Type': 'application/json' } }) : mockFetch(input, init);
    });
  }
  const releases = Object.keys(recorded).filter((k) => k.startsWith('monitoring_')).map((k) => k.slice('monitoring_'.length));

  it.each(releases)('release page of %s: every app in its state, every part not proven listed with what to do', async (rel) => {
    serveRecorded();
    open(release(rel));
    await screen.findByRole('heading', { name: 'Does Argus receive this release’s errors?' });
    const apps = recorded[`monitoring_${rel}`]!.data.apps;
    await waitFor(() => expect(document.querySelectorAll('.monitoring-app')).toHaveLength(apps.length));
    expect([...document.querySelectorAll('.monitoring-app')].map((e) => e.getAttribute('data-state'))).toEqual(apps.map((a) => a.state));
    const notProven = apps.flatMap((a) => a.parts.filter((p) => p.status !== 'proven' && p.status !== 'not_applicable').map((p) => p.id)).sort();
    expect([...document.querySelectorAll('.monitoring-app [data-part]')].map((e) => e.getAttribute('data-part')).sort()).toEqual(notProven);
    expect(document.querySelectorAll('.monitoring-app [data-part] .fix')).toHaveLength(notProven.length);
  });

  it('Data intake lists every recorded app with a link to its release', async () => {
    serveRecorded();
    open('/p/atlas/intake');
    const panel = await screen.findByRole('region', { name: /Monitoring of live releases/ });
    const apps = recorded.monitoring!.data.apps;
    await waitFor(() => expect(panel.querySelectorAll('li[data-state]')).toHaveLength(apps.length));
    expect([...panel.querySelectorAll('li[data-state] a.strong-link')].map((a) => a.textContent)).toEqual(apps.map((a) => a.release));
  });
});
