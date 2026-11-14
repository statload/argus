// Mock routes of the G15 screens (investigation, flows, release verdicts, intake, processing, alert editing and
// test messages). The read answers are real: recorded from a seeded server by scripts/dashboard-check/record.py
// (invented data, project `shop`), so the dashboard is tested against the shapes the server actually sends.

import type { AlertDelivery, Envelope, Json } from '../api/types';
import raw from './recorded/shop.json?raw';

type Rec = Record<string, Envelope<Json>>;
let cache: Rec | null = null;
/** The recorded answers, parsed once (a fresh copy per call so a test can change one). */
export function recorded(name: string): Envelope<Json> | null {
  cache ??= JSON.parse(raw) as Rec;
  const hit = cache[name];
  return hit ? (JSON.parse(JSON.stringify(hit)) as Envelope<Json>) : null;
}

export interface G15Helpers {
  json: (status: number, body: unknown) => Response;
  fail: (status: number, code: string, message: string) => Response;
  refuseWrite: (hasCsrf: boolean) => Response | null;
  findIssue: (ref: string) => { id: string; short_id: number } | null;
  state: {
    canWrite: boolean;
    alertRules: Array<{ id: string; name: string; enabled: boolean; [k: string]: unknown }>;
    alertDeliveries: Map<string, AlertDelivery[]>;
  };
}

/** Which recorded issue stands in for a mock issue: by short id, so a test always sees the same one. */
const LABELS = ['api', 'offer', 'range', 'payout'] as const;
export const recordedLabel = (shortId: number) => LABELS[shortId % LABELS.length]!;

export const g15State = {
  ingest: null as Json | null,
  lastTest: new Map<string, number>(),
  attempts: new Map<string, Json[]>(),
  rerun: new Set<number>(),
  /** Flow timeouts an admin set in this test (null = cleared). */
  flowTimeouts: new Map<string, number | null>(),
  /** A test's triage answer (`data` of GET …/triage) instead of the recorded one: a configured provider. */
  triage: null as Json | null,
  /** Reproduction runs per issue id (synthetic: the recording predates reproduction runs). */
  repro: new Map<string, Json[]>(),
  /** The newest run's status a test sets up for every issue (`null`: no run). */
  reproStatus: null as string | null,
};

export function resetG15(): void {
  g15State.ingest = null;
  g15State.lastTest.clear();
  g15State.attempts.clear();
  g15State.rerun.clear();
  g15State.flowTimeouts.clear();
  g15State.triage = null;
  g15State.repro.clear();
  g15State.reproStatus = null;
}

type Ctx = { q: URLSearchParams; body: unknown; m: RegExpExecArray; hasCsrf: boolean };
type Route = [method: string, pattern: RegExp, handler: (ctx: Ctx) => Response];

export function g15Routes(h: G15Helpers): Route[] {
  const answer = (name: string, patch?: (e: Envelope<Json>) => void): Response => {
    const e = recorded(name);
    if (!e) return h.fail(404, 'not_found', 'not found');
    patch?.(e);
    return h.json(200, e);
  };
  const issuePart = (part: string) => ({ m }: Ctx) => {
    const issue = h.findIssue(m[1]!);
    if (!issue) return h.fail(404, 'not_found', 'issue not found');
    return answer(`${part}_${recordedLabel(issue.short_id)}`, part === 'triage' && g15State.triage ? (e) => { e.data = g15State.triage!; } : undefined);
  };
  const adminRead = (name: string) => ({ hasCsrf }: Ctx) => h.refuseWrite(hasCsrf) ?? answer(name);
  const releaseName = (m: RegExpExecArray) => decodeURIComponent(m[1]!);

  return [
    ...['impact', 'causal-graph', 'coverage', 'dependencies', 'flags', 'suspect-commits', 'symbolication', 'fix-verification', 'triage', 'flow-impact']
      .map<Route>((part) => ['GET', new RegExp(`^/issues/([^/]+)/${part}$`), issuePart(part)]),
    ['GET', /^\/issues\/([^/]+)\/fix-attempts$/, (ctx) => {
      const issue = h.findIssue(ctx.m[1]!);
      if (!issue) return h.fail(404, 'not_found', 'issue not found');
      const added = g15State.attempts.get(issue.id) ?? [];
      return answer(`fix-attempts_${recordedLabel(issue.short_id)}`, (e) => { e.data = [...added, ...(e.data as Json[])]; });
    }],
    ['POST', /^\/issues\/([^/]+)\/fix-attempts$/, ({ m, body, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const issue = h.findIssue(m[1]!);
      if (!issue) return h.fail(404, 'not_found', 'issue not found');
      const b = (body ?? {}) as { pr_url?: string; commit_sha?: string };
      if (!b.pr_url && !b.commit_sha) return h.fail(400, 'invalid_fix_attempt', 'pr_url or commit_sha is required');
      if (b.pr_url && !b.pr_url.startsWith('https://')) return h.fail(400, 'invalid_fix_attempt', 'pr_url must be an https URL');
      const now = new Date().toISOString();
      const attempt = {
        id: `0193b2c4-f000-7000-8000-${String(g15State.attempts.size + 1).padStart(12, '0')}`, issue_id: issue.id, state: 'opened', stage: 'opened',
        status_line: b.pr_url ? `${b.pr_url} open → not merged yet` : `commit ${b.commit_sha} → not merged yet`, pr_url: b.pr_url ?? null, pr_number: null,
        commit_sha: b.commit_sha ?? null, merge_commit_sha: null, branch: null, agent: null, summary: null, release: null, created_at: now, updated_at: now, created_by: 'user:deniz@atlas.example',
      };
      g15State.attempts.set(issue.id, [attempt, ...(g15State.attempts.get(issue.id) ?? [])]);
      return h.json(201, { schema_version: 1, data: attempt, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] });
    }],
    // Reproduction (docs/adr/0040): synthetic answers in the server's shape.
    ['GET', /^\/issues\/([^/]+)\/repro\/runs$/, ({ m }) => {
      const issue = h.findIssue(m[1]!);
      if (!issue) return h.fail(404, 'not_found', 'issue not found');
      const done = g15State.reproStatus
        ? [{ id: 'run-1', issue_id: issue.id, state: 'done', purpose: 'reproduce', status: g15State.reproStatus, base_url: 'https://staging.atlas.example', build: {}, test_sha256: null,
             fix_attempt_id: null, evidence: { verdict: { why: g15State.reproStatus === 'reproduced' ? "An observed failure has this issue's fingerprint: the run produced the failure production recorded." : 'The steps ran as recorded and the failure did not occur on this build.' } },
             outcome: {}, requested_by: null, reported_by: 'key:ci', created_at: new Date().toISOString(), finished_at: new Date().toISOString() }]
        : [];
      const runs = [...(g15State.repro.get(issue.id) ?? []), ...done];
      const newest = done[0] as { status: string } | undefined;
      const statement = !newest ? 'Not run: no run of a generated test has been reported.' : newest.status === 'reproduced'
        ? "Reproduced: a run of the generated test produced this issue's failure (the same grouping fingerprint)." : 'Not reproduced: the run carried out the steps and the failure did not occur.';
      return h.json(200, { schema_version: 1, data: { reproduction: { status: newest?.status ?? 'not_run', statement, why: (done[0] as { evidence: { verdict: { why: string } } } | undefined)?.evidence.verdict.why ?? null,
        base_url: newest ? 'https://staging.atlas.example' : null }, fix_check: null, runs, runner: { allowed_base_urls: ['https://staging.atlas.example'] } },
        evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] });
    }],
    ['GET', /^\/issues\/([^/]+)\/repro\/tests$/, () => h.json(200, { schema_version: 1, data: {
      manifest: { status: 'generated', interactions_recorded: 3, fixtures_needed: [], values_withheld: [{ step: 4, kind: 'email', length: '9-32', supply: 'values["input:role=textbox name=E-mail"] in argus-repro.config.json' }], faults_staged: [] },
      files: [{ path: 'argus-repro-412.spec.mjs', role: 'test', text: '// test' }, { path: 'argus-repro-412.steps.mjs', role: 'steps', text: '// steps' }, { path: 'argus-repro-412.manifest.json', role: 'manifest', text: '{}' }],
      test_sha256: null }, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] })],
    ['POST', /^\/issues\/([^/]+)\/repro\/run-requests$/, ({ m, body, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const issue = h.findIssue(m[1]!);
      if (!issue) return h.fail(404, 'not_found', 'issue not found');
      const b = (body ?? {}) as { base_url?: string };
      if (b.base_url !== 'https://staging.atlas.example') return h.fail(403, 'forbidden', "base_url is not one of this project's runner.allowed_base_urls");
      const run = { id: `queued-${(g15State.repro.get(issue.id) ?? []).length + 1}`, issue_id: issue.id, state: 'queued', purpose: 'reproduce', status: null, base_url: b.base_url, build: {},
                    test_sha256: null, fix_attempt_id: null, evidence: {}, outcome: {}, requested_by: 'user:deniz@atlas.example', reported_by: null, created_at: new Date().toISOString(), finished_at: null };
      g15State.repro.set(issue.id, [run, ...(g15State.repro.get(issue.id) ?? [])]);
      return h.json(200, { schema_version: 1, data: run, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] });
    }],
    ['GET', /^\/flows$/, () => answer('flows')],
    ['GET', /^\/flows\/([^/]+)$/, ({ m }) => answer(`flow_${decodeURIComponent(m[1]!)}`, (e) => {
      const t = g15State.flowTimeouts.get(decodeURIComponent(m[1]!));
      const d = e.data as { timeout?: Record<string, Json> | null };
      if (t !== undefined && d.timeout) {
        d.timeout = t === null
          ? { ...d.timeout, setting_seconds: null }
          : { ...d.timeout, seconds: t, source: 'setting', setting_seconds: t, explanation: `${t} s: set for this flow by a project admin (allowed 1 s – 86400 s).` };
      }
    })],
    ['PUT', /^\/flows\/([^/]+)\/settings$/, ({ m, body, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const t = (body as { timeout_seconds?: number | null } | null)?.timeout_seconds ?? null;
      if (t !== null && (!Number.isInteger(t) || t < 1 || t > 86_400)) return h.fail(400, 'invalid_settings', 'timeout_seconds: 1..86400 or null');
      g15State.flowTimeouts.set(decodeURIComponent(m[1]!), t);
      return h.json(200, { schema_version: 1, data: { flow: decodeURIComponent(m[1]!), timeout: { seconds: t ?? 1800, source: t === null ? 'default' : 'setting', setting_seconds: t, derived_seconds: null } }, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] });
    }],
    ['GET', /^\/releases\/([^/]+)\/regressions$/, ({ m }) => answer(recorded(`regressions_${releaseName(m)}`) ? `regressions_${releaseName(m)}` : 'regressions_web@3.1.0', (e) => {
      (e.data as Record<string, Json>).release = releaseName(m);
      // A release named `…+outage` carries the health an outage gets (docs/adr/0030), as
      // scripts/release-scenarios.sh records it; the recorded seed predates release health.
      if (releaseName(m).endsWith('+outage')) {
        for (const scope of (e.data as { scopes: Array<Record<string, Json>> }).scopes) {
          scope.health = {
            state: 'incident', reasons: ['not_release_specific'],
            summary: '1 thing(s) are worse, in the same hours for other releases too or after this release had been healthy: an incident, not this release\'s change.',
            counts: { signals_regressed: 0, signals_not_release_specific: 0, signals_shared_incident: 1 },
          };
        }
      }
    })],
    ['GET', /^\/releases\/([^/]+)\/flow-impact$/, ({ m }) => answer(recorded(`release_flow_impact_${releaseName(m)}`) ? `release_flow_impact_${releaseName(m)}` : 'release_flow_impact_web@3.1.0')],
    ['GET', /^\/releases\/([^/]+)\/commits$/, ({ m }) => answer(recorded(`commits_${releaseName(m)}`) ? `commits_${releaseName(m)}` : 'commits_api@2.4.1')],
    ['GET', /^\/fix-verifications$/, () => answer('fix_verifications')],
    ['GET', /^\/settings\/ingest$/, () => answer('settings_ingest', (e) => { if (g15State.ingest) (e.data as Record<string, Json>).settings = g15State.ingest; })],
    ['PUT', /^\/settings\/ingest$/, ({ body, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const b = (body ?? {}) as Record<string, Json>;
      const unknown = Object.keys(b).find((k) => !['max_events_per_minute', 'max_errors_per_minute', 'max_per_kind_per_minute', 'sample_rates', 'flood', 'artifact_storage', 'event_budget'].includes(k));
      if (unknown) return h.fail(400, 'invalid_settings', `unknown field ${unknown}`);
      g15State.ingest = b;
      return answer('settings_ingest', (e) => { (e.data as Record<string, Json>).settings = b; });
    }],
    ['GET', /^\/stats\/ingest-drops$/, () => answer('ingest_drops')],
    ['GET', /^\/stats\/flood$/, () => answer('stats_flood')],
    ['GET', /^\/diagnose$/, () => answer('diagnose')],
    ['GET', /^\/alarms$/, adminRead('alarms')],
    ['GET', /^\/jobs\/metrics$/, adminRead('job_metrics')],
    ['GET', /^\/jobs\/dead$/, ({ hasCsrf }) => h.refuseWrite(hasCsrf) ?? answer('jobs_dead', (e) => {
      (e.data as { jobs: Json[] }).jobs = [{ id: 4711, kind: 'symbolicate', lane: 'symbolication', attempts: 5, last_error: 'artifact store unreachable: connection refused', dead_at: new Date(Date.now() - 3_600_000).toISOString() }]
        .filter((j) => !g15State.rerun.has(j.id));
    })],
    ['POST', /^\/jobs\/(\d+)\/rerun$/, ({ m, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const id = Number(m[1]);
      if (id !== 4711) return h.fail(404, 'not_found', 'job not found');
      if (g15State.rerun.has(id)) return h.fail(409, 'not_dead', 'the job is not dead (already queued or running again)');
      g15State.rerun.add(id);
      return h.json(200, { schema_version: 1, data: { id, result: 'queued' }, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings: [] });
    }],
    ['PATCH', /^\/alert-rules\/([^/]+)$/, ({ m, body, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const rule = h.state.alertRules.find((r) => r.id === decodeURIComponent(m[1]!));
      if (!rule) return h.fail(404, 'not_found', 'alert rule not found');
      const b = (body ?? {}) as Record<string, Json>;
      if ('trigger' in b || 'channel' in b) return h.fail(400, 'invalid_rule', 'trigger and channel cannot be changed; create a new rule');
      if (typeof b.name === 'string' && (b.name.trim() === '' || b.name.length > 100)) return h.fail(400, 'invalid_rule', 'name must be 1..100 characters');
      if ('min_priority' in b && b.min_priority !== null && !['urgent', 'high', 'medium', 'low'].includes(String(b.min_priority))) return h.fail(400, 'invalid_rule', 'min_priority must be urgent|high|medium|low');
      for (const k of ['name', 'enabled', 'min_level', 'min_priority', 'environment', 'cooldown_secs', 'notify_recovery']) if (k in b) rule[k] = b[k] === '' ? null : b[k];
      const secret = b.rotate_signing_secret === true ? 'whsec_rotated0000000000000000000000000000000000000000000000000000' : undefined;
      const warnings = [...(secret ? ['The new signing secret is shown once and the old one no longer verifies: deliveries still queued are signed with the new secret.'] : []),
        ...(b.enabled === false ? ['Deliveries of this rule that were still queued are dropped, not sent later.'] : [])];
      return h.json(200, { schema_version: 1, data: { rule, ...(secret ? { signing_secret: secret } : {}) }, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null, warnings });
    }],
    ['POST', /^\/alert-rules\/([^/]+)\/test$/, ({ m, hasCsrf }) => {
      const refused = h.refuseWrite(hasCsrf);
      if (refused) return refused;
      const rule = h.state.alertRules.find((r) => r.id === decodeURIComponent(m[1]!));
      if (!rule) return h.fail(404, 'not_found', 'alert rule not found');
      if (!rule.enabled) return h.fail(409, 'rule_disabled', 'the rule is disabled; enable it to send a test message');
      const minute = Math.floor(Date.now() / 60_000);
      if (g15State.lastTest.get(rule.id) === minute) return h.fail(409, 'test_too_soon', 'a test message of this rule was queued less than a minute ago; its outcome is in the deliveries');
      g15State.lastTest.set(rule.id, minute);
      const delivery: AlertDelivery = { id: `0193b2c4-d000-7000-8000-${String(minute % 1e12).padStart(12, '0')}`, issue_id: null, trigger: 'test', state: 'sent', attempts: 1, response_status: 204, last_error: null, created_at: new Date().toISOString(), sent_at: new Date().toISOString() };
      h.state.alertDeliveries.set(rule.id, [delivery, ...(h.state.alertDeliveries.get(rule.id) ?? [])]);
      return h.json(200, { schema_version: 1, data: { delivery_id: delivery.id, state: 'pending' }, evidence_refs: [], coverage: {}, truncated: false, next_cursor: null,
        warnings: ['The test message is queued like an alert and sent by the worker within seconds; its result (sent, retrying, gave up, with the target\'s answer) appears in this rule\'s deliveries.'] });
    }],
  ];
}
