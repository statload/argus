// Mock answers of the release monitoring check (docs/adr/0038) for the `atlas` project: every state
// (proven, partly, not proven, no traffic) and every part not proven at least once, worded the way the
// server words them. Tests replace the answer through `monitoringMock`.

import type { Canary, MonitoringApp, MonitoringPart, MonitoringPartId, ReleaseMonitoring } from '../api/monitoring';
import type { Json } from '../api/types';
import { REL, SET, ago } from './fixtures';

const MIN = 60_000;
const HOUR = 60 * MIN;

type PartSeed = Partial<Omit<MonitoringPart, 'id'>> & { status: MonitoringPart['status'] };
const part = (id: MonitoringPartId, seed: PartSeed): MonitoringPart => ({ id, since: null, reason: null, fix: null, evidence: {}, ...seed });
const proven = (id: MonitoringPartId, sinceAgo: number, evidence: Record<string, Json> = {}): MonitoringPart => part(id, { status: 'proven', since: ago(sinceAgo), evidence });
const notNeeded = (id: MonitoringPartId, reason: string): MonitoringPart => part(id, { status: 'not_applicable', reason });

/** The not-proven sentence of every part, as the server sends it (reason, fix, evidence). */
export const MISSING: Record<MonitoringPartId, PartSeed> = {
  events: {
    status: 'missing', since: ago(40 * MIN),
    reason: 'No event of this release has arrived from this app.',
    fix: 'Check that the build of this release has the Argus key and the release name set, then run `argus-build verify --release`.',
    evidence: { events: 0, window_minutes: 60 },
  },
  sdk_health: {
    status: 'missing', since: ago(38 * MIN),
    reason: 'The Argus SDK in this release reports that it is switched off.',
    fix: 'Ask a developer to check that the SDK is started with `enabled: true` in this build.',
    evidence: { health_reports: 4, disabled: 4 },
  },
  symbols: {
    status: 'missing', since: ago(39 * MIN),
    reason: 'The files of this exact build were not uploaded, so stack traces stay unreadable.',
    fix: 'Add `argus-build upload` to the build step of this release and build again.',
    evidence: { artifact_set_id: null, events_unsymbolicated: 31 },
  },
  trace_link: {
    status: 'missing', since: ago(2 * HOUR),
    reason: 'Requests from the app reach the backend, but none of them carries a trace id.',
    fix: 'Ask a developer to add the backend address to `tracePropagationTargets` in the app.',
    evidence: { app_requests: 812, linked: 0 },
  },
  expected_kinds: {
    status: 'missing', since: ago(90 * MIN),
    reason: 'The previous release sent page speed measurements; this one has sent none.',
    fix: 'Ask a developer whether web vitals were switched off on purpose in this release.',
    evidence: { previous_release: REL.webPrev, missing_kinds: ['web_vital'] },
  },
  not_silenced: {
    status: 'missing', since: ago(37 * MIN),
    reason: 'Every user of this release declined consent, so the app sends nothing about them.',
    fix: 'Check the consent screen of this release: it may decline by default.',
    evidence: { consent_denied_share: 1 },
  },
  canary: {
    status: 'missing', since: ago(35 * MIN),
    reason: 'The test error of this build never arrived.',
    fix: 'Run `argus-build verify --release` again and look at the step it names.',
    evidence: { canary_id: '0193b2c4-c000-7000-8000-000000000c01', state: 'expired' },
  },
};

const missing = (id: MonitoringPartId, patch: Partial<MonitoringPart> = {}): MonitoringPart => ({ ...part(id, MISSING[id]), ...patch });
const unknown = (id: MonitoringPartId, reason: string, fix: string | null = null, sinceAgo = 30 * MIN): MonitoringPart =>
  part(id, { status: 'unknown', since: ago(sinceAgo), reason, fix });

function app(platform: string, environment: string | null, state: MonitoringApp['state'], summary: string, parts: MonitoringPart[], sinceAgo: number, liveAgo: number | null): MonitoringApp {
  return { platform, environment, state, since: ago(sinceAgo), live_since: liveAgo === null ? null : ago(liveAgo), summary, parts };
}

/** Every app of every release in the mock project, newest release first. */
export function monitoringFixture(): ReleaseMonitoring[] {
  const rel = (release: string, apps: MonitoringApp[]): ReleaseMonitoring => ({ schema: 'argus.release_monitoring', schema_version: 1, release, apps });
  return [
    rel(REL.mobile, [
      app('ios', 'production', 'not_proven', 'Events arrive, but the SDK reports that it is off and nothing about real users comes through.', [
        proven('events', 40 * MIN, { events: 1204 }),
        missing('sdk_health'),
        missing('symbols'),
        missing('not_silenced'),
        missing('canary'),
        unknown('expected_kinds', 'There is no previous release of this app to compare with.', null, 40 * MIN),
        notNeeded('trace_link', 'This app calls no backend of this project.'),
      ], 37 * MIN, 40 * MIN),
      app('android', 'production', 'proven', 'Argus receives this app’s errors, readable, and its test error arrived.', [
        proven('events', 39 * HOUR), proven('sdk_health', 39 * HOUR), proven('symbols', 39 * HOUR, { artifact_set_id: 'android-3.8.0-212' }),
        proven('expected_kinds', 38 * HOUR), proven('not_silenced', 39 * HOUR), proven('canary', 39 * HOUR, { canary_id: '0193b2c4-c000-7000-8000-000000000c02' }),
        notNeeded('trace_link', 'This app calls no backend of this project.'),
      ], 38 * HOUR, 40 * HOUR),
    ]),
    rel(REL.web, [
      app('web', 'production', 'partly', 'Errors arrive and are readable, but requests to the backend are not linked and page speed data stopped.', [
        proven('events', 50 * HOUR, { events: 18_420 }), proven('sdk_health', 50 * HOUR), proven('symbols', 50 * HOUR, { artifact_set_id: SET.web }),
        missing('trace_link'),
        missing('expected_kinds'),
        proven('not_silenced', 50 * HOUR),
        unknown('canary', 'No test error was registered for this release, so the whole path is not proven.', 'Run `argus-build verify --release` in the build step of the next release.', 50 * HOUR),
      ], 2 * HOUR, 51 * HOUR),
      app('web', 'staging', 'no_traffic', 'Nobody has used this release in staging yet, so nothing can be proven.', [
        missing('events', { since: ago(3 * HOUR) }),
        unknown('sdk_health', 'The SDK has not reported yet.'), unknown('symbols', 'No error to check the uploaded files against yet.'),
        unknown('expected_kinds', 'Nothing arrived to compare.'), unknown('not_silenced', 'Nothing arrived to check.'), unknown('canary', 'No test error was registered.'),
        notNeeded('trace_link', 'The staging backend reports to another project.'),
      ], 3 * HOUR, null),
    ]),
    rel(REL.api, [
      app('node', 'production', 'proven', 'Argus receives this service’s errors, readable, and its test error arrived.', [
        proven('events', 5 * 24 * HOUR), proven('sdk_health', 5 * 24 * HOUR), proven('symbols', 5 * 24 * HOUR), proven('trace_link', 5 * 24 * HOUR),
        proven('expected_kinds', 5 * 24 * HOUR), proven('not_silenced', 5 * 24 * HOUR), proven('canary', 5 * 24 * HOUR),
      ], 5 * 24 * HOUR, 5 * 24 * HOUR),
    ]),
  ];
}

/** An app with every part missing at once (tests: each part's sentence on screen). */
export function allMissingApp(): MonitoringApp {
  return app('web', null, 'not_proven', 'Argus has not proven anything about this app.',
    (Object.keys(MISSING) as MonitoringPartId[]).map((id) => missing(id)), 40 * MIN, 40 * MIN);
}

export const CANARY: Canary = {
  id: '0193b2c4-c000-7000-8000-000000000c02', release: REL.mobile, platform: 'android', environment: 'production', expires_at: ago(39 * HOUR - 15 * MIN), state: 'arrived',
  arrivals: [{
    event_id: '0193b2c4-c000-7000-8000-0000000e0c02', issue_id: '0193b2c4-c000-7000-8000-0000000i0c02', canary_issue: true, platform: 'android', release: REL.mobile,
    artifact_set_id: 'android-3.8.0-212', received_at: ago(39 * HOUR), symbolication_status: 'symbolicated',
    top_frame: { file: 'src/argus/verify.ts', line: 12, column: 9, function: 'throwVerificationError', in_app: true }, grouping: 'canary',
  }],
};

/** What the mock answers; a test sets `releases` (or `status` for an error) and `resetMonitoringMock` restores it. */
export const monitoringMock = {
  releases: null as ReleaseMonitoring[] | null,
  /** HTTP status to fail every monitoring read with (e.g. 500), or null. */
  status: null as number | null,
  /** Answer only after this promise resolves (loading state). */
  hold: null as Promise<void> | null,
};
export function resetMonitoringMock(): void {
  monitoringMock.releases = null;
  monitoringMock.status = null;
  monitoringMock.hold = null;
}

const WARNING = 'The monitoring check is evaluated by the worker every few minutes; a part is proven only by data Argus received.';

type Ctx = { q: URLSearchParams; m: RegExpExecArray };
type Route = [method: string, pattern: RegExp, handler: (ctx: Ctx) => Response | Promise<Response>];
type Helpers = { env: (data: unknown, extra?: { warnings?: string[] }) => Response; fail: (status: number, code: string, message: string) => Response };

/** Routes of the check, for the populated project (`atlas`) and the empty one. */
export function monitoringRoutes(h: Helpers, empty = false): Route[] {
  const data = () => (empty ? [] : monitoringMock.releases ?? monitoringFixture());
  const guard = async (answer: () => Response): Promise<Response> => {
    if (monitoringMock.hold) await monitoringMock.hold;
    if (monitoringMock.status) return h.fail(monitoringMock.status, 'internal', 'the monitoring check could not be read');
    return answer();
  };
  return [
    ['GET', /^\/releases\/([^/]+)\/monitoring$/, ({ q, m }) => guard(() => {
      const release = decodeURIComponent(m[1]!);
      const platform = q.get('platform');
      const hit = data().find((r) => r.release === release);
      const apps = (hit?.apps ?? []).filter((a) => !platform || a.platform === platform);
      return h.env({ schema: 'argus.release_monitoring', schema_version: 1, release, apps }, { warnings: [WARNING] });
    })],
    // As crates/server/src/monitoring sends it: the apps flat, each with its release, newest first.
    ['GET', /^\/monitoring$/, () => guard(() => h.env({ schema: 'argus.release_monitoring', schema_version: 1,
      apps: data().flatMap((r) => r.apps.map((a) => ({ ...a, release: r.release }))) }, { warnings: [WARNING] }))],
    ['GET', /^\/canaries\/([^/]+)$/, ({ m }) => guard(() => (!empty && decodeURIComponent(m[1]!) === CANARY.id ? h.env(CANARY) : h.fail(404, 'not_found', 'canary not found')))],
  ];
}
