// Mock routes of outcome expectations (docs/adr/0039), shaped like crates/server/src/outcomes.rs and
// crates/storage-postgres/src/outcomes/read.rs: same fields, same warnings, the server's sentences verbatim
// (crates/domain/src/outcome.rs `explain_path`, `Loss::sentence`).

import type { IssueOutcomeData, OutcomeBucketCounts, OutcomeDetailExpectation, OutcomeExpectation, OutcomeInstance, OutcomeRates } from '../api/outcomes';
import type { Envelope, Json } from '../api/types';
import { ISSUE, ago } from './fixtures';

const MIN = 60_000;
const HOUR = 3_600_000;

const MEANING = '`met`: fulfilled by the deadline with every declared value and state as expected. `late`: fulfilled correctly after the deadline. `unmet`: no fulfilment by the deadline (plus the settle time), and nothing says one could have been lost. `wrong`: fulfilled with a value or state the expectation does not allow. `unknown`: no fulfilment, but telemetry that could have carried it was lost (SDK drops on the fulfilling side, quota or sampling of a rule\'s events) — not a judgement. Rates are shares of settled instances (met + late + unmet + wrong); `unknown` is a share of everything judged.';
const LIKELY = 'A path that says `likely` is read from what did NOT happen elsewhere (no job of the fulfilling route ran / it ran for others): a strong hint, not proof.';
const RULE_CHANGE = 'Workers pick a rule change up within 30 s. Events already processed are not matched again: a rule counts from now on (no backfill).';
const PRIVACY = 'Business keys are stored as keyed digests unless the app opted in (show_key) or a rule stores keys; compared values are never stored, only whether they matched.';

/** `read::rates` */
function rates(c: Pick<OutcomeBucketCounts, 'met' | 'late' | 'unmet' | 'wrong' | 'unknown'>): OutcomeRates {
  const settled = c.met + c.late + c.unmet + c.wrong;
  const judged = settled + c.unknown;
  const share = (x: number, of: number) => (of > 0 ? x / of : null);
  return {
    settled, judged, met: share(c.met, settled), late: share(c.late, settled), unmet: share(c.unmet, settled), wrong: share(c.wrong, settled),
    failure: share(c.unmet + c.wrong, settled), unknown: share(c.unknown, judged),
  };
}

function counts(expected: number, met: number, late: number, unmet: number, wrong: number, unknown: number, mean: number | null = null, max: number | null = null): OutcomeBucketCounts {
  const c = { expected, met, late, unmet, wrong, unknown, duplicates: 0, fulfil_ms: { mean: met + late > 0 ? mean : null, max: met + late > 0 ? max : null } };
  return { ...c, rates: rates(c) };
}

type Seed = Omit<OutcomeExpectation, 'health'>;

const SEEDS: Seed[] = [
  {
    name: 'payment.captured', source: 'sdk', rule: null, enabled: true, critical: true, store_keys: false,
    fulfilled_by: { platforms: { node: ago(5 * MIN) }, routes: { 'payments/capture': ago(5 * MIN) } }, untracked_events: 0,
    first_seen_at: ago(30 * 24 * HOUR), last_seen_at: ago(2 * MIN),
    counts: { ...counts(1_245, 1_180, 22, 14, 3, 6, 8_420, 172_000), pending: 15, overdue_settling: 2, fulfilments_waiting_for_expectation: 1 },
    issues: [
      { issue_id: ISSUE.outcomeUnmet, short_id: 430, mode: 'unmet', environment: 'production', state: 'new', priority: 'high' },
      { issue_id: '0193b2c4-5000-7000-8000-000000000431', short_id: 431, mode: 'wrong', environment: 'production', state: 'acknowledged', priority: 'medium' },
    ],
  },
  {
    name: 'welcome.email.sent', source: 'rule', enabled: true, critical: false, store_keys: true,
    rule: {
      trigger: { kind: 'domain', name: 'signup.completed', key: 'account_id', status: 'ok', where: {} },
      fulfil: { kind: 'span', name: 'mail/send-welcome', key: 'account_id', status: 'ok', where: {} },
      within_seconds: 600, critical: false, compare: [], state: null,
    },
    fulfilled_by: { platforms: { node: ago(9 * MIN) }, routes: { 'mail/send-welcome': ago(9 * MIN) } }, untracked_events: 4,
    first_seen_at: ago(12 * 24 * HOUR), last_seen_at: ago(9 * MIN),
    counts: { ...counts(402, 399, 0, 0, 0, 3, 41_000, 212_000), pending: 6, overdue_settling: 0, fulfilments_waiting_for_expectation: 0 },
    issues: [],
  },
  {
    name: 'invoice.generated', source: 'sdk', rule: null, enabled: true, critical: false, store_keys: false,
    fulfilled_by: { platforms: { node: ago(30 * MIN) }, routes: { 'billing/invoice': ago(30 * MIN) } }, untracked_events: 0,
    first_seen_at: ago(60 * 24 * HOUR), last_seen_at: ago(30 * MIN),
    counts: { ...counts(88, 86, 2, 0, 0, 0, 2_300, 95_000), pending: 0, overdue_settling: 0, fulfilments_waiting_for_expectation: 0 },
    issues: [],
  },
  {
    name: 'export.ready', source: 'sdk', rule: null, enabled: false, critical: false, store_keys: false,
    fulfilled_by: { platforms: {}, routes: {} }, untracked_events: 0,
    first_seen_at: ago(90 * 24 * HOUR), last_seen_at: ago(40 * 24 * HOUR),
    counts: { ...counts(0, 0, 0, 0, 0, 0), pending: 0, overdue_settling: 0, fulfilments_waiting_for_expectation: 0 },
    issues: [],
  },
];

export const outcomeState = { enabled: new Map<string, boolean>() };
export function resetOutcomes(): void {
  outcomeState.enabled.clear();
}

/** `read::list`: health from the counters, the admin's `enabled` applied. */
function item(seed: Seed): OutcomeExpectation {
  const enabled = outcomeState.enabled.get(seed.name) ?? seed.enabled;
  const c = seed.counts;
  const health = !enabled ? 'disabled' : c.unmet + c.wrong > 0 ? 'failing' : c.unknown > 0 ? 'unknown' : c.rates.settled > 0 ? 'ok' : 'no_data';
  return JSON.parse(JSON.stringify({ ...seed, enabled, health })) as OutcomeExpectation;
}

function instance(over: Partial<OutcomeInstance> & Pick<OutcomeInstance, 'verdict' | 'expected_at'>): OutcomeInstance {
  const within = over.within_ms ?? 120_000;
  const expected = Date.parse(over.expected_at!);
  return {
    first_verdict: null, revised_at: null, key: null, key_digest: '9f2c61d0a4e7', environment: 'production', release: 'api@2.4.1', platform: 'node', critical: true,
    deadline_at: new Date(expected + within).toISOString(), within_ms: within, fulfilled_at: null, fulfil_ms: null, share_of_deadline: null, fulfil_release: null, fulfil_route: null,
    check: null, duplicates: 0, conflicting_fulfilments: 0, judged_at: new Date(expected + within + 60_000).toISOString(), path: null, loss: null,
    subject_id: null, session_id: null, trace_id: null, operation_id: null, expect_event_id: null, issue_id: null,
    ...over,
  };
}

function fulfilled(at: string, ms: number, within = 120_000): Pick<OutcomeInstance, 'expected_at' | 'fulfilled_at' | 'fulfil_ms' | 'share_of_deadline' | 'within_ms'> {
  return { expected_at: at, fulfilled_at: new Date(Date.parse(at) + ms).toISOString(), fulfil_ms: ms, share_of_deadline: ms / within, within_ms: within };
}

const COMPLETED_WITHOUT = 'The worker ran and completed (payments/capture), but wrote nothing: no fulfilment of payment.captured followed. A job that completes is not the same as a correct result.';
const WORKER_SILENT = 'No job of payments/capture ran anywhere since the expectation: the worker is down or its queue is stuck.';
const LOSS_SENTENCE = 'Unknown, not broken: the fulfilling side\'s SDK dropped 40 event(s) in this window (queue_overflow); the fulfilment may have been one of them.';

const PATH_COMPLETED = { kind: 'completed_without_fulfilment', sentence: COMPLETED_WITHOUT, jobs_ok: 1, jobs_failed: 0, job_routes: ['payments/capture'], errors: 0, traced: true, fulfilling_route: 'payments/capture', fulfilling_route_ran: true };
const PATH_SILENT = { kind: 'worker_silent', sentence: WORKER_SILENT, jobs_ok: 0, jobs_failed: 0, job_routes: [], errors: 0, traced: true, fulfilling_route: 'payments/capture', fulfilling_route_ran: false };

/** The recent unmet / wrong / unknown instances of payment.captured, newest first. */
function paymentFailures(): OutcomeInstance[] {
  return [
    instance({ verdict: 'unmet', first_verdict: 'unmet', expected_at: ago(25 * MIN + 2 * MIN), path: PATH_COMPLETED, key_digest: '4be0a17c93d2', subject_id: 'usr_8f41c2',
      trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', issue_id: ISSUE.outcomeUnmet, expect_event_id: '0193b2c4-9100-7000-8000-000000000001' }),
    instance({ verdict: 'wrong', first_verdict: 'wrong', ...fulfilled(ago(50 * MIN), 4_100), fulfil_route: 'payments/capture', key: 'ord_10442', key_digest: 'c01d9e8b2a44',
      check: { mismatched: ['amount', 'currency'], not_compared: ['tax'], state_not_allowed: null, state_missing: false }, issue_id: '0193b2c4-5000-7000-8000-000000000431', subject_id: 'usr_2c90aa' }),
    instance({ verdict: 'unknown', first_verdict: 'unknown', expected_at: ago(2 * HOUR), key_digest: 'e7713f0b5c28', release: 'api@2.4.1',
      loss: { sdk_dropped: { queue_overflow: 40 }, quota_refused: 0, server_sampled: 0, sdk_sampled_out: 0, not_assessed: false, possible: true, sentence: LOSS_SENTENCE } }),
    instance({ verdict: 'late', first_verdict: 'unmet', revised_at: ago(3 * HOUR - 6 * MIN), ...fulfilled(ago(3 * HOUR), 172_000), fulfil_route: 'payments/capture', path: PATH_SILENT,
      key_digest: '1a6f0cc2d9b3', issue_id: ISSUE.outcomeUnmet, subject_id: 'usr_77d01e' }),
    instance({ verdict: 'unmet', first_verdict: 'unmet', expected_at: ago(21 * HOUR), release: 'api@2.4.0', path: PATH_SILENT, key_digest: '5d29e4a1b07f', issue_id: ISSUE.outcomeUnmet, subject_id: 'usr_0a3b19' }),
  ];
}

function paymentSlowest(): OutcomeInstance[] {
  return [
    instance({ verdict: 'late', first_verdict: 'unmet', ...fulfilled(ago(3 * HOUR), 172_000), fulfil_route: 'payments/capture', key_digest: '1a6f0cc2d9b3' }),
    instance({ verdict: 'late', first_verdict: 'late', ...fulfilled(ago(5 * HOUR), 133_000), fulfil_route: 'payments/capture', key_digest: '88e1b2f04c6a', release: 'api@2.4.0' }),
    instance({ verdict: 'met', first_verdict: 'met', ...fulfilled(ago(7 * HOUR), 112_500), fulfil_route: 'payments/capture', key: 'ord_10391', key_digest: 'aa02c7d913e5' }),
    instance({ verdict: 'met', first_verdict: 'met', ...fulfilled(ago(9 * HOUR), 61_200), fulfil_route: 'payments/capture', key_digest: '3c77d0e2f981' }),
  ];
}

function series(seed: Seed): OutcomeDetailExpectation['series'] {
  if (seed.counts.expected === 0) return [];
  const now = Math.floor(Date.now() / HOUR) * HOUR;
  // Six busy hours, newest last; the failures fall into the last three.
  const shares = [0.15, 0.16, 0.17, 0.18, 0.17, 0.17];
  return shares.map((s, i) => {
    const late = i >= 3 ? Math.round(seed.counts.late / 3) : 0;
    const unmet = i >= 3 ? Math.round(seed.counts.unmet / 3) : 0;
    const wrong = i === 5 ? seed.counts.wrong : 0;
    const unknown = i === 4 ? seed.counts.unknown : 0;
    const met = Math.round(seed.counts.met * s);
    return { at: new Date(now - (shares.length - i) * HOUR).toISOString(), ...counts(met + late + unmet + wrong + unknown, met, late, unmet, wrong, unknown, seed.counts.fulfil_ms.mean, seed.counts.fulfil_ms.max) };
  });
}

function detail(seed: Seed): OutcomeDetailExpectation {
  const base = item(seed);
  const pay = seed.name === 'payment.captured';
  return {
    ...base,
    series: series(seed),
    series_unit: 'hour',
    releases: pay
      ? [
          { release: 'api@2.4.1', environment: 'production', platform: 'node', ...counts(905, 850, 20, 11, 3, 6, 9_100, 172_000) },
          { release: 'api@2.4.0', environment: 'production', platform: 'node', ...counts(340, 330, 2, 3, 0, 0, 6_600, 133_000) },
        ]
      : seed.counts.expected > 0 ? [{ release: 'api@2.4.1', environment: 'production', platform: 'node', ...seed.counts }] : [],
    release_health: pay ? [{ release: 'api@2.4.1', environment: 'production', platform: 'node', verdict: 'regressed' }] : [],
    slowest: pay ? paymentSlowest() : [],
    recent_failures: pay
      ? paymentFailures()
      : seed.name === 'welcome.email.sent'
        ? [instance({ verdict: 'unknown', first_verdict: 'unknown', expected_at: ago(4 * HOUR), within_ms: 600_000, key: 'acct_5521', key_digest: '0f3e9a7c21bd', critical: false,
            loss: { sdk_dropped: {}, quota_refused: 0, server_sampled: 3, sdk_sampled_out: 0, not_assessed: false, possible: true,
                    sentence: 'Unknown, not broken: server-side sampling dropped 3 event(s) of the fulfilling kind; the fulfilment may have been one of them.' } })]
        : [],
    unmet_paths: pay ? [{ kind: 'worker_silent', count: 9 }, { kind: 'completed_without_fulfilment', count: 5 }, { kind: 'not_traced', count: 1 }] : [],
  };
}

function issueOutcome(): IssueOutcomeData {
  const examples = paymentFailures().filter((i) => i.issue_id === ISSUE.outcomeUnmet);
  return {
    name: 'payment.captured', mode: 'unmet', environment: 'production', source: 'sdk', rule: null, critical: true,
    fulfilled_by: SEEDS[0]!.fulfilled_by,
    summary: '14 expectation(s) of payment.captured had no fulfilment by their deadline. 2 of them arrived after the deadline (late, not lost).',
    totals: { instances: 14, late_after_all: 2, still_unmet: 12, wrong: 0, subjects: 12, releases: 2 },
    paths: [
      { kind: 'worker_silent', example: WORKER_SILENT, count: 9 },
      { kind: 'completed_without_fulfilment', example: COMPLETED_WITHOUT, count: 5 },
    ],
    examples,
    privacy: PRIVACY,
  };
}

/** `coverage()` of the server: the warnings every outcome answer carries. */
function warningsOf(items: OutcomeExpectation[]): string[] {
  const unknown = items.reduce((n, e) => n + e.counts.unknown, 0);
  const untracked = items.reduce((n, e) => n + e.untracked_events, 0);
  const out: string[] = [];
  if (unknown > 0) out.push(`${unknown} expectation(s) in the window are \`unknown\`: their fulfilment may have been lost with telemetry the fulfilling side dropped. They are in no rate; unmet rates are therefore lower bounds of what actually failed.`);
  if (untracked > 0) out.push(`${untracked} event(s) matched a rule but carried no usable key (missing, or rewritten by the scrubber) and are not tracked: keep personal data out of business keys.`);
  return out;
}
const coverageOf = (items: OutcomeExpectation[]): Record<string, Json> => ({ meaning: MEANING, unmet_rate: items.some((e) => e.counts.unknown > 0) ? 'lower_bound' : 'exact', settle_seconds_default: 60 });

function windowOf(q: URLSearchParams) {
  const hours = Math.min(2160, Math.max(1, Number.parseInt(q.get('hours') ?? '24', 10) || 24));
  const to = Math.floor(Date.now() / HOUR) * HOUR + HOUR;
  return { from: new Date(to - hours * HOUR).toISOString(), to: new Date(to).toISOString() };
}

type Ctx = { q: URLSearchParams; body: unknown; m: RegExpExecArray; hasCsrf: boolean };
type Route = [method: string, pattern: RegExp, handler: (ctx: Ctx) => Response];
export interface OutcomeHelpers {
  json: (status: number, body: unknown) => Response;
  fail: (status: number, code: string, message: string) => Response;
  refuseWrite: (hasCsrf: boolean) => Response | null;
  findIssue: (ref: string) => { id: string; short_id: number } | null;
}

const envelope = <T,>(data: T, extra: Partial<Envelope<T>> = {}): Envelope<T> => ({
  schema_version: 1, data, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [], ...extra,
});

export function outcomeRoutes(h: OutcomeHelpers): Route[] {
  const ok = <T,>(data: T, extra: Partial<Envelope<T>> = {}) => h.json(200, envelope(data, extra));
  const detailAnswer = (name: string, q: URLSearchParams, extraWarnings: string[] = []) => {
    const seed = SEEDS.find((s) => s.name === name);
    if (!seed) return h.fail(404, 'not_found', 'outcome not found');
    const d = detail(seed);
    const refs = [`outcome:${name}`, ...d.recent_failures.flatMap((f) => [f.issue_id && `issue:${f.issue_id}`, f.trace_id && `trace:${f.trace_id}`, f.expect_event_id && `event:${f.expect_event_id}`].filter((x): x is string => !!x))];
    return ok({ window: windowOf(q), expectation: d }, { evidence_refs: [...new Set(refs)].sort(), coverage: coverageOf([d]), warnings: [...warningsOf([d]), LIKELY, ...extraWarnings] });
  };
  return [
    ['GET', /^\/outcomes$/, ({ q }) => {
      // Failing first, then critical, then busy (the server's order).
      const items = SEEDS.map(item).sort((a, b) =>
        Number(a.health !== 'failing') - Number(b.health !== 'failing') || Number(!a.critical) - Number(!b.critical) || b.counts.expected - a.counts.expected || (a.name < b.name ? -1 : 1));
      return ok({ window: windowOf(q), expectations: items }, { evidence_refs: items.map((e) => `outcome:${e.name}`), coverage: coverageOf(items), warnings: warningsOf(items) });
    }],
    ['GET', /^\/outcomes\/([^/]+)$/, ({ m, q }) => detailAnswer(decodeURIComponent(m[1]!), q)],
    ['PUT', /^\/outcomes\/([^/]+)$/, ({ m, body, hasCsrf, q }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const name = decodeURIComponent(m[1]!);
      const b = body as Record<string, Json> | null;
      if (typeof b !== 'object' || b === null || Array.isArray(b)) return h.fail(400, 'invalid_settings', 'body must be a JSON object');
      const unknown = Object.keys(b).find((k) => !['rule', 'enabled', 'critical', 'store_keys'].includes(k));
      if (unknown) return h.fail(400, 'invalid_settings', `unknown field "${unknown}" (allowed: rule, enabled, critical, store_keys)`);
      if ('enabled' in b && b.enabled !== null && typeof b.enabled !== 'boolean') return h.fail(400, 'invalid_settings', 'enabled must be a boolean');
      if (!SEEDS.some((s) => s.name === name)) return h.fail(404, 'not_found', 'outcome not found');
      if (typeof b.enabled === 'boolean') outcomeState.enabled.set(name, b.enabled);
      const res = detailAnswer(name, q, [RULE_CHANGE]);
      return res;
    }],
    ['GET', /^\/issues\/([^/]+)\/outcome$/, ({ m }) => {
      const issue = h.findIssue(m[1]!);
      if (!issue) return h.fail(404, 'not_found', 'issue not found');
      if (issue.id !== ISSUE.outcomeUnmet) return ok({ status: 'not_an_outcome_issue' }, { evidence_refs: [`issue:${issue.id}`], coverage: { meaning: MEANING } });
      const d = issueOutcome();
      return ok(d, { evidence_refs: [`issue:${issue.id}`, 'outcome:payment.captured', ...d.examples.flatMap((e) => (e.trace_id ? [`trace:${e.trace_id}`] : []))], coverage: { meaning: MEANING } });
    }],
  ];
}
