// Mock of the noise and budget controls (docs/adr/0041, docs/protocol/noise-controls-v1.md) for the `atlas`
// project: mute / snooze, per-issue sampling, alert digest / quiet hours, the event budget and the triage
// settings, with the server's checks, `previous` / `undo` on every write and the history rows. Tests change the
// stored state through `noiseMock` and fail every read / write with `noiseMock.status`.

import type { BudgetClass, Delivery, EventBudget, HistoryRow, Mute, MuteBody, SampledHour, Sampling, TriageSettingsValue } from '../api/noise';
import type { Json } from '../api/types';
import { ALERT_RULES, ISSUES, MOCK_USER, ago } from './fixtures';

const HOUR = 3_600_000;
const ME = `user:${MOCK_USER.email}`;

export const PRICED_MODELS = ['claude-fable-5', 'claude-fable-5-1', 'claude-fable-5-2', 'claude-haiku-5-5', 'claude-opus-5', 'claude-opus-5-5', 'claude-sonnet-5', 'claude-sonnet-5-5'];

export const BUDGET_CLASSES: BudgetClass[] = [
  { class: 'low', kinds: ['network', 'navigation', 'lifecycle', 'health (except sdk.health and monitor check-ins)', 'any event at level debug'], dropped_from: 0.8 },
  { class: 'normal', kinds: ['domain', 'span'], dropped_from: 1 },
  { class: 'session', kinds: ['session'], dropped_from: null, note: 'kept: release health counts sessions' },
  { class: 'error', kinds: ['error'], dropped_from: null },
  { class: 'crash', kinds: ['crash'], dropped_from: null },
];

interface Stored<T> { value: T; history: HistoryRow[] }

export interface NoiseMockState {
  mutes: Map<string, Stored<Mute | null>>;
  sampling: Map<string, Stored<Sampling | null> & { hours: SampledHour[] }>;
  delivery: Map<string, Stored<Delivery> & { held: number }>;
  budget: Stored<EventBudget | null> & { events: number; dropped: number };
  triage: Stored<TriageSettingsValue | null> & { available: boolean; spentCents: number; calls: number };
  /** Fail every noise read and write with this HTTP status. */
  status: number | null;
  /** Fail only writes with this status and code (e.g. 400 invalid_mute). */
  writeError: { status: number; code: string; message: string } | null;
  /** Answer only after this promise resolves (loading states). */
  hold: Promise<void> | null;
}

const issueId = (shortId: number) => ISSUES.find((i) => i.short_id === shortId)!.id;
export const NOISY_ISSUE = 412; // sampled, many events from few people
export const MUTED_ISSUE = 356; // muted until it regresses
export const DIGEST_RULE = ALERT_RULES[1]!.id; // "Regressions to #mobile": one message an hour, 3 held

const row = (at: number, value: Json | null, previous: Json | null, cause: 'user' | 'automatic' = 'user', note: string | null = null): HistoryRow =>
  ({ at: ago(at), actor: cause === 'automatic' ? 'system' : ME, cause, previous, value, note });

function lifts(m: MuteBody, people: number): string {
  const parts: string[] = [];
  if (m.until) parts.push(`on ${m.until.slice(0, 16).replace('T', ' ')} UTC`);
  if (m.until_regression) parts.push('when the issue comes back after it was resolved');
  if (m.until_more_people) parts.push(`when ${m.until_more_people} more people are affected (it had ${people} when muted)`);
  return `Alerts for this issue are paused until the first of: ${parts.join('; ')}. Its events are still stored and counted.`;
}
const muteOf = (body: MuteBody, people: number, at: string): Mute => ({ ...body, people_at_mute: people, muted_by: ME, muted_at: at, lifts_when: lifts(body, people) });

function seed(): Omit<NoiseMockState, 'status' | 'writeError' | 'hold'> {
  const hours: SampledHour[] = Array.from({ length: 6 }, (_, i) => ({ hour: new Date(Math.floor((Date.now() - i * HOUR) / HOUR) * HOUR).toISOString(), kept: 50, sampled: 320 - i * 40, people_sampled: 2 }));
  return {
    // No issue is muted by default: muted issues leave the default issue list, and the other screens' tests
    // count that list. Tests mute one with `seedMute`.
    mutes: new Map(),
    sampling: new Map([[issueId(NOISY_ISSUE), {
      value: { keep_per_hour: 50, set_by: ME, set_at: ago(7 * HOUR) }, hours,
      history: [row(7 * HOUR, { keep_per_hour: 50 }, { keep_per_hour: 200 }), row(30 * HOUR, { keep_per_hour: 200 }, null)],
    }]]),
    delivery: new Map([[DIGEST_RULE, { value: { digest_minutes: 60, quiet_hours: null }, held: 3, history: [row(3 * 86_400_000, { digest_minutes: 60, quiet_hours: null }, { digest_minutes: null, quiet_hours: null })] }]]),
    budget: { value: { period: 'day', max_events: 50_000 }, events: 41_200, dropped: 830, history: [row(5 * 86_400_000, { period: 'day', max_events: 50_000 }, null)] },
    triage: {
      value: { enabled: true, monthly_budget_usd_cents: 15_000, max_rounds: 3, min_level: 'error', triggers: ['new_issue', 'regression'], model: 'claude-opus-5-5' },
      available: true, spentCents: 4_212, calls: 61, history: [],
    },
  };
}

export const noiseMock: NoiseMockState = { ...seed(), status: null, writeError: null, hold: null };
export function resetNoiseMock(): void {
  Object.assign(noiseMock, seed(), { status: null, writeError: null, hold: null });
}

/** Mutes an issue of the mock "two days ago, until it comes back", with an automatic end in its history before. */
export function seedMute(shortId = MUTED_ISSUE): string {
  const id = issueId(shortId);
  const body: MuteBody = { until: null, until_regression: true, until_more_people: null, reason: 'Known chunk cache problem, fix in 3.2' };
  const older: MuteBody = { until: ago(3 * 86_400_000), until_regression: false, until_more_people: null, reason: null };
  noiseMock.mutes.set(id, {
    value: muteOf(body, 41, ago(2 * 86_400_000)),
    history: [row(2 * 86_400_000, body as unknown as Json, null), row(3 * 86_400_000, null, older as unknown as Json, 'automatic', 'the mute date passed'), row(4 * 86_400_000, older as unknown as Json, null)],
  });
  return id;
}

/** What the issue rows carry (`mute`, `sampling`). */
export function issueNoiseFields(id: string): { mute: Mute | null; sampling: { keep_per_hour: number } | null } {
  const m = noiseMock.mutes.get(id)?.value ?? null;
  const s = noiseMock.sampling.get(id)?.value ?? null;
  return { mute: m, sampling: s ? { keep_per_hour: s.keep_per_hour } : null };
}
export const ruleDelivery = (id: string): Delivery => noiseMock.delivery.get(id)?.value ?? { digest_minutes: null, quiet_hours: null };

// ---- routes ---------------------------------------------------------------------------------

type Ctx = { body: unknown; m: RegExpExecArray; hasCsrf: boolean };
type Route = [method: string, pattern: RegExp, handler: (ctx: Ctx) => Response | Promise<Response>];
export interface NoiseHelpers {
  env: (data: unknown, extra?: { warnings?: string[]; coverage?: Record<string, Json> }) => Response;
  fail: (status: number, code: string, message: string) => Response;
  refuseWrite: (hasCsrf: boolean) => Response | null;
  findIssue: (ref: string) => { id: string; subjects_affected: number } | null;
  slug: string;
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const HHMM = /^([01]\d|2[0-3]):[0-5]\d$/;
const clone = <T,>(v: T): T => (v === null || v === undefined ? v : JSON.parse(JSON.stringify(v)));

export function noiseRoutes(h: NoiseHelpers): Route[] {
  const p = `projects/${h.slug}`;
  const undo = (path: string, previous: unknown) => (previous === null ? { method: 'DELETE', path, body: null } : { method: 'PUT', path, body: previous });
  const write = (hasCsrf: boolean): Response | null => {
    const refused = h.refuseWrite(hasCsrf);
    if (refused) return refused;
    if (noiseMock.writeError) return h.fail(noiseMock.writeError.status, noiseMock.writeError.code, noiseMock.writeError.message);
    return null;
  };
  const guard = async (answer: () => Response): Promise<Response> => {
    if (noiseMock.hold) await noiseMock.hold;
    if (noiseMock.status) return h.fail(noiseMock.status, 'internal', 'the noise controls could not be read');
    return answer();
  };
  const issue = (ref: string) => h.findIssue(ref);
  const record = <T,>(s: Stored<T>, previous: Json | null, value: Json | null) => { s.history.unshift({ at: new Date().toISOString(), actor: ME, cause: 'user', previous, value, note: null }); s.history.splice(20); };
  const muteBody = (m: Mute): MuteBody => ({ until: m.until, until_regression: m.until_regression, until_more_people: m.until_more_people, reason: m.reason });

  const budgetData = () => {
    const b = noiseMock.budget.value;
    const day = new Date(); day.setUTCHours(0, 0, 0, 0);
    const end = new Date(day.getTime() + 86_400_000);
    const fraction = b ? Math.round((noiseMock.budget.events / b.max_events) * 1000) / 1000 : 0;
    return {
      budget: clone(b),
      usage: b ? { period_start: day.toISOString(), period_end: end.toISOString(), events: noiseMock.budget.events, fraction, stage: fraction >= 1 ? 'timeline_off' : fraction >= 0.8 ? 'shedding_low' : 'normal' } : null,
      classes: BUDGET_CLASSES, dropped_in_period: noiseMock.budget.dropped, history: clone(noiseMock.budget.history),
    };
  };
  const triageData = () => {
    const s = noiseMock.triage.value ?? { enabled: false, monthly_budget_usd_cents: 0, max_rounds: 3, min_level: 'error', triggers: ['new_issue', 'regression'], model: 'claude-sonnet-5-5' };
    const cap = s.monthly_budget_usd_cents;
    const remaining = Math.max(0, cap - noiseMock.triage.spentCents);
    return {
      settings: clone(s), available: noiseMock.triage.available, provider: 'anthropic', default_model: 'claude-sonnet-5-5', priced_models: PRICED_MODELS, prices_as_of: '2026-11-14',
      limits: { max_rounds: 3, triggers: ['new_issue', 'regression'], max_monthly_budget_usd_cents: 1_000_000 },
      budget: { month: new Date().toISOString().slice(0, 7), period: 'calendar month, UTC', cap_usd_cents: cap, spent_usd: noiseMock.triage.spentCents / 100, remaining_usd: remaining / 100, model_calls: noiseMock.triage.calls, exhausted: remaining === 0 },
    };
  };

  return [
    // ---- mute ----
    ['GET', /^\/issues\/([^/]+)\/mute$/, ({ m }) => guard(() => {
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      const s = noiseMock.mutes.get(i.id);
      return h.env({ issue_id: i.id, muted: !!s?.value, mute: clone(s?.value ?? null), history: clone(s?.history ?? []) },
        s?.value ? { warnings: ['A muted issue only stops alerting: its events are stored and it still counts for release health, regressions, priority and people affected.'] } : {});
    })],
    ['PUT', /^\/issues\/([^/]+)\/mute$/, ({ m, body, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      if (!isObj(body)) return h.fail(400, 'invalid_mute', 'body must be an object');
      const b: MuteBody = { until: (body.until as string | null) ?? null, until_regression: body.until_regression === true, until_more_people: (body.until_more_people as number | null) ?? null, reason: typeof body.reason === 'string' ? body.reason.trim().slice(0, 200) || null : null };
      if (!b.until && !b.until_regression && !b.until_more_people) return h.fail(400, 'invalid_mute', 'say when the mute ends: until (a date), until_regression (true) or until_more_people (a number); a mute without an end is not offered');
      if (b.until && Date.parse(b.until) <= Date.now()) return h.fail(400, 'invalid_mute', 'until must be in the future');
      const s = noiseMock.mutes.get(i.id) ?? { value: null, history: [] };
      const previous = s.value ? muteBody(s.value) : null;
      s.value = muteOf(b, i.subjects_affected, new Date().toISOString());
      record(s, previous as Json | null, b as unknown as Json);
      noiseMock.mutes.set(i.id, s);
      return h.env({ issue_id: i.id, mute: clone(s.value), previous, undo: undo(`${p}/issues/${i.id}/mute`, previous) }, { warnings: [s.value.lifts_when] });
    })],
    ['DELETE', /^\/issues\/([^/]+)\/mute$/, ({ m, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      const s = noiseMock.mutes.get(i.id);
      const previous = s?.value ? muteBody(s.value) : null;
      if (s && previous) { s.value = null; record(s, previous as unknown as Json, null); }
      return h.env({ issue_id: i.id, mute: null, previous, undo: undo(`${p}/issues/${i.id}/mute`, previous) });
    })],

    // ---- sampling ----
    ['GET', /^\/issues\/([^/]+)\/sampling$/, ({ m }) => guard(() => {
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      const s = noiseMock.sampling.get(i.id);
      const hours = s?.hours ?? [];
      return h.env({ issue_id: i.id, sampling: clone(s?.value ?? null), counts: { sampled_events: hours.reduce((n, x) => n + x.sampled, 0), hours: clone(hours) }, history: clone(s?.history ?? []) },
        { coverage: { hours: 'the newest 48 UTC hours of receipt with a count' } });
    })],
    ['PUT', /^\/issues\/([^/]+)\/sampling$/, ({ m, body, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      const n = isObj(body) ? body.keep_per_hour : undefined;
      if (typeof n !== 'number' || !Number.isInteger(n) || n < 1 || n > 100_000) return h.fail(400, 'invalid_sampling', 'keep_per_hour must be 1..=100000');
      const s = noiseMock.sampling.get(i.id) ?? { value: null, history: [], hours: [] };
      const previous = s.value ? { keep_per_hour: s.value.keep_per_hour } : null;
      s.value = { keep_per_hour: n, set_by: ME, set_at: new Date().toISOString() };
      record(s, previous, { keep_per_hour: n });
      noiseMock.sampling.set(i.id, s);
      return h.env({ issue_id: i.id, sampling: clone(s.value), previous, undo: undo(`${p}/issues/${i.id}/sampling`, previous) });
    })],
    ['DELETE', /^\/issues\/([^/]+)\/sampling$/, ({ m, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const i = issue(m[1]!);
      if (!i) return h.fail(404, 'not_found', 'issue not found');
      const s = noiseMock.sampling.get(i.id);
      const previous = s?.value ? { keep_per_hour: s.value.keep_per_hour } : null;
      if (s && previous) { s.value = null; record(s, previous, null); }
      return h.env({ issue_id: i.id, sampling: null, previous, undo: undo(`${p}/issues/${i.id}/sampling`, previous) });
    })],

    // ---- delivery ----
    ['GET', /^\/alert-rules\/([^/]+)\/delivery$/, ({ m }) => guard(() => {
      const id = decodeURIComponent(m[1]!);
      if (!ALERT_RULES.some((r) => r.id === id)) return h.fail(404, 'not_found', 'alert rule not found');
      const s = noiseMock.delivery.get(id);
      const held = s?.held ?? 0;
      return h.env({ rule_id: id, delivery: ruleDelivery(id), held: { count: held, next_send_at: held ? new Date(Math.ceil(Date.now() / HOUR) * HOUR).toISOString() : null }, history: clone(s?.history ?? []) });
    })],
    ['PUT', /^\/alert-rules\/([^/]+)\/delivery$/, ({ m, body, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const id = decodeURIComponent(m[1]!);
      if (!ALERT_RULES.some((r) => r.id === id)) return h.fail(404, 'not_found', 'alert rule not found');
      if (!isObj(body)) return h.fail(400, 'invalid_delivery', 'body must be an object');
      const d = body as unknown as Delivery;
      if (d.digest_minutes !== null && (typeof d.digest_minutes !== 'number' || d.digest_minutes < 5 || d.digest_minutes > 1440)) return h.fail(400, 'invalid_delivery', 'digest_minutes must be 5..=1440 or null');
      if (d.quiet_hours) {
        const q = d.quiet_hours;
        if (!HHMM.test(q.start) || !HHMM.test(q.end)) return h.fail(400, 'invalid_delivery', 'quiet_hours.start and quiet_hours.end must be times like 22:00');
        if (q.start === q.end) return h.fail(400, 'invalid_delivery', 'quiet_hours.start and quiet_hours.end must differ');
        if (!(q.timezone === 'UTC' || /^[A-Z][A-Za-z_]+\/[A-Za-z_/-]+$/.test(q.timezone))) return h.fail(400, 'invalid_delivery', `quiet_hours.timezone "${q.timezone}" is not a time zone name (like Europe/Istanbul or UTC)`);
      }
      const s = noiseMock.delivery.get(id) ?? { value: { digest_minutes: null, quiet_hours: null }, history: [], held: 0 };
      const previous = clone(s.value);
      s.value = { digest_minutes: d.digest_minutes ?? null, quiet_hours: d.quiet_hours ? { ...d.quiet_hours, urgent_bypass: d.quiet_hours.urgent_bypass === true } : null };
      record(s, previous as unknown as Json, clone(s.value) as unknown as Json);
      noiseMock.delivery.set(id, s);
      return h.env({ rule_id: id, delivery: clone(s.value), held: { count: s.held, next_send_at: null }, previous, undo: { method: 'PUT', path: `${p}/alert-rules/${id}/delivery`, body: previous } });
    })],

    // ---- event budget ----
    ['GET', /^\/settings\/event-budget$/, () => guard(() => h.env(budgetData(), { coverage: { period: 'UTC calendar day or month', counted: 'events stored (canary events never count)' } }))],
    ['PUT', /^\/settings\/event-budget$/, ({ body, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      let next: EventBudget | null = null;
      if (body !== null && body !== undefined) {
        if (!isObj(body) || (body.period !== 'day' && body.period !== 'month')) return h.fail(400, 'invalid_budget', 'period must be day or month');
        const n = body.max_events;
        if (typeof n !== 'number' || !Number.isInteger(n) || n < 1 || n > 1e12) return h.fail(400, 'invalid_budget', 'event_budget.max_events must be 1..=1000000000000');
        next = { period: body.period, max_events: n };
      }
      const previous = clone(noiseMock.budget.value);
      noiseMock.budget.value = next;
      record(noiseMock.budget, previous as unknown as Json, next as unknown as Json);
      return h.env({ ...budgetData(), previous, undo: { method: 'PUT', path: `${p}/settings/event-budget`, body: previous } });
    })],

    // ---- triage settings (no history in the answer, like the server) ----
    ['GET', /^\/settings\/triage$/, () => guard(() => h.env(triageData()))],
    ['PUT', /^\/settings\/triage$/, ({ body, hasCsrf }) => guard(() => {
      const refused = write(hasCsrf);
      if (refused) return refused;
      const b = (isObj(body) ? body : {}) as Partial<TriageSettingsValue>;
      const next: TriageSettingsValue = { enabled: b.enabled === true, monthly_budget_usd_cents: b.monthly_budget_usd_cents ?? 0, max_rounds: b.max_rounds ?? 3, min_level: b.min_level ?? 'error', triggers: b.triggers ?? ['new_issue', 'regression'], model: b.model ?? 'claude-sonnet-5-5' };
      if (next.enabled && next.monthly_budget_usd_cents === 0) return h.fail(400, 'invalid_settings', 'monthly_budget_usd_cents must be greater than 0 to enable triage (it is the hard monthly cap)');
      if (next.enabled && !noiseMock.triage.available) return h.fail(400, 'triage_not_configured', 'triage cannot be enabled: no model provider key is configured on this server');
      if (!PRICED_MODELS.includes(next.model)) return h.fail(400, 'unknown_model_price', `model "${next.model}" has no price on this server, so its monthly budget could not be enforced. Priced models: ${PRICED_MODELS.join(', ')}.`);
      const previous = clone(noiseMock.triage.value);
      noiseMock.triage.value = next;
      record(noiseMock.triage, previous as unknown as Json, next as unknown as Json);
      return h.env({ ...triageData(), previous, undo: { method: 'PUT', path: `${p}/settings/triage`, body: previous ?? {} } });
    })],
  ];
}

/** The empty project: no budget, triage off and unavailable. */
export function noiseEmptyRoutes(h: NoiseHelpers): Route[] {
  return [
    ['GET', /^\/settings\/event-budget$/, () => h.env({ budget: null, usage: null, classes: BUDGET_CLASSES, dropped_in_period: 0, history: [] })],
    ['GET', /^\/settings\/triage$/, () => h.env({
      settings: { enabled: false, monthly_budget_usd_cents: 0, max_rounds: 3, min_level: 'error', triggers: ['new_issue', 'regression'], model: 'claude-sonnet-5-5' },
      available: false, provider: 'anthropic', default_model: 'claude-sonnet-5-5', priced_models: PRICED_MODELS, prices_as_of: '2026-11-14',
      limits: { max_rounds: 3, triggers: ['new_issue', 'regression'], max_monthly_budget_usd_cents: 1_000_000 },
      budget: { month: new Date().toISOString().slice(0, 7), period: 'calendar month, UTC', cap_usd_cents: 0, spent_usd: 0, remaining_usd: 0, model_calls: 0, exhausted: true },
    }, { warnings: ['Triage is unavailable on this server: no provider key is configured (ARGUS_TRIAGE_ANTHROPIC_API_KEY). It cannot be enabled.'] })],
  ];
}
