// Noise and budget controls (docs/adr/0041, contract docs/protocol/noise-controls-v1.md): mute / snooze an
// issue, keep only the first N events of an issue per hour, hold a rule's alerts for a digest or quiet hours,
// the project's event budget, and the triage model and monthly cap. Every write answers the value it
// replaced (`previous`) and the one call that restores it (`undo`); every read lists the newest changes
// (`history`). The server may add fields, never rename these.

import { ApiError, envelope, seg } from './client';
import type { Envelope, Json } from './types';

// ---- common ---------------------------------------------------------------------------------

/** The one call that restores the value before a change (path below `/api/v1`). */
export interface Undo {
  method: 'PUT' | 'DELETE' | (string & {});
  path: string;
  body: Json | null;
}

/** One change of a control, newest first, at most 20. `actor: "system"` with `cause: "automatic"`. */
export interface HistoryRow {
  at: string;
  actor: string | null;
  cause: 'user' | 'automatic' | (string & {});
  previous: Json | null;
  value: Json | null;
  note: string | null;
}

/** What every write answers on top of the new value. */
export interface ChangeAnswer<P = Json> {
  previous: P | null;
  undo: Undo;
}

// ---- issue mute / snooze --------------------------------------------------------------------

/** The body of `PUT …/issues/{issue}/mute`: at least one end; the first one met ends the mute. */
export interface MuteBody {
  until: string | null;
  until_regression: boolean;
  until_more_people: number | null;
  reason: string | null;
}

export interface Mute extends MuteBody {
  people_at_mute: number;
  muted_by: string | null;
  muted_at: string;
  /** One plain sentence from the server: when the mute ends. */
  lifts_when: string;
}

export interface MuteState {
  issue_id: string;
  muted: boolean;
  mute: Mute | null;
  history: HistoryRow[];
}
export interface MuteChange extends ChangeAnswer<MuteBody> {
  issue_id: string;
  mute: Mute | null;
}

// ---- per-issue sampling ---------------------------------------------------------------------

export interface Sampling {
  keep_per_hour: number;
  set_by: string | null;
  set_at: string;
}
export interface SampledHour {
  hour: string;
  kept: number;
  sampled: number;
  /** People of the occurrences whose full event was not kept; they are in the issue's people count. */
  people_sampled: number;
}
export interface SamplingState {
  issue_id: string;
  sampling: Sampling | null;
  counts: { sampled_events: number; hours: SampledHour[] };
  history: HistoryRow[];
}
export interface SamplingChange extends ChangeAnswer<{ keep_per_hour: number }> {
  issue_id: string;
  sampling: Sampling | null;
}

// ---- alert digest / quiet hours -------------------------------------------------------------

export interface QuietHours {
  start: string;
  end: string;
  timezone: string;
  urgent_bypass: boolean;
}
export interface Delivery {
  digest_minutes: number | null;
  quiet_hours: QuietHours | null;
}
export interface Held {
  count: number;
  next_send_at: string | null;
}
export interface DeliveryState {
  rule_id: string;
  delivery: Delivery;
  held: Held;
  history: HistoryRow[];
}
export interface DeliveryChange extends ChangeAnswer<Delivery> {
  rule_id: string;
  delivery: Delivery;
  held: Held;
}

// ---- project event budget -------------------------------------------------------------------

export type BudgetPeriod = 'day' | 'month';
export interface EventBudget {
  period: BudgetPeriod | (string & {});
  max_events: number;
}
export type BudgetStage = 'normal' | 'shedding_low' | 'timeline_off';
export interface BudgetUsage {
  period_start: string;
  period_end: string;
  events: number;
  fraction: number;
  stage: BudgetStage | (string & {});
}
export interface BudgetClass {
  class: 'low' | 'normal' | 'session' | 'error' | 'crash' | (string & {});
  kinds: string[];
  /** Share of the budget from which this class is not stored; `null` = always kept. */
  dropped_from: number | null;
  note?: string;
}
export interface BudgetState {
  budget: EventBudget | null;
  usage: BudgetUsage | null;
  classes: BudgetClass[];
  dropped_in_period: number;
  history: HistoryRow[];
}
export type BudgetChange = BudgetState & ChangeAnswer<EventBudget>;

// ---- triage settings ------------------------------------------------------------------------

export interface TriageSettingsValue {
  enabled: boolean;
  monthly_budget_usd_cents: number;
  max_rounds: number;
  min_level: string;
  triggers: string[];
  model: string;
}
export interface TriageBudget {
  month: string;
  cap_usd_cents: number;
  spent_usd: number;
  remaining_usd: number;
  model_calls: number;
  exhausted: boolean;
  spent_micro_usd?: number;
  reserved_micro_usd?: number;
}
export interface TriageSettingsState {
  settings: TriageSettingsValue;
  /** A provider key is configured on the server: triage can be switched on. */
  available: boolean;
  provider?: string;
  default_model: string;
  /** Every model id the server accepts (it has a price for each). */
  priced_models: string[];
  prices_as_of?: string | null;
  /** Price per million tokens, when a server sends it. */
  prices?: Record<string, { input_per_mtok?: number; output_per_mtok?: number } | undefined>;
  limits?: { max_rounds?: number; triggers?: string[]; max_monthly_budget_usd_cents?: number };
  budget: TriageBudget;
  /** History of this setting, when a server sends it. */
  history?: HistoryRow[];
}
export type TriageSettingsChange = TriageSettingsState & ChangeAnswer<TriageSettingsValue>;

/** The short form of the issue's triage runs this screen needs (`GET …/issues/{issue}/triage`). */
export interface TriageRuns {
  automatic_run?: { run_id: string; issue_id: string; at: string; trigger: string } | null;
  runs?: Array<{ run_id?: string; run_kind?: 'automatic' | 'manual' | (string & {}); state?: string; created_at?: string; trigger?: string }>;
}

// ---- calls ----------------------------------------------------------------------------------

const p = (project: string) => `/projects/${seg(project)}`;
type Opt = { signal?: AbortSignal };

/**
 * Runs an `undo` the server answered. Only a call on this project's own settings is made: a path the
 * server never sends (another project, another route) is refused instead of followed.
 */
export function applyUndo(project: string, undo: Undo): Promise<Envelope<Record<string, Json>>> {
  const path = undo.path.replace(/^\/+/, '').replace(/^api\/v1\//, '');
  const own = path.startsWith(`projects/${project}/`) || path.startsWith(`projects/${encodeURIComponent(project)}/`);
  if (!own || path.includes('..') || (undo.method !== 'PUT' && undo.method !== 'DELETE')) {
    return Promise.reject(new ApiError(0, 'invalid_undo', 'The server answered an undo this screen does not make. Change the setting back by hand.'));
  }
  return envelope<Record<string, Json>>(undo.method, `/${path}`, undo.method === 'PUT' ? { body: undo.body } : {});
}

export const noiseApi = {
  getMute: (project: string, issue: string, o: Opt = {}) => envelope<MuteState>('GET', `${p(project)}/issues/${seg(issue)}/mute`, o),
  putMute: (project: string, issue: string, body: MuteBody) => envelope<MuteChange>('PUT', `${p(project)}/issues/${seg(issue)}/mute`, { body }),
  deleteMute: (project: string, issue: string) => envelope<MuteChange>('DELETE', `${p(project)}/issues/${seg(issue)}/mute`),

  getSampling: (project: string, issue: string, o: Opt = {}) => envelope<SamplingState>('GET', `${p(project)}/issues/${seg(issue)}/sampling`, o),
  putSampling: (project: string, issue: string, keepPerHour: number) =>
    envelope<SamplingChange>('PUT', `${p(project)}/issues/${seg(issue)}/sampling`, { body: { keep_per_hour: keepPerHour } }),
  deleteSampling: (project: string, issue: string) => envelope<SamplingChange>('DELETE', `${p(project)}/issues/${seg(issue)}/sampling`),

  getDelivery: (project: string, ruleId: string, o: Opt = {}) => envelope<DeliveryState>('GET', `${p(project)}/alert-rules/${seg(ruleId)}/delivery`, o),
  putDelivery: (project: string, ruleId: string, body: Delivery) => envelope<DeliveryChange>('PUT', `${p(project)}/alert-rules/${seg(ruleId)}/delivery`, { body }),

  getBudget: (project: string, o: Opt = {}) => envelope<BudgetState>('GET', `${p(project)}/settings/event-budget`, o),
  /** `null` turns the budget off. */
  putBudget: (project: string, body: EventBudget | null) => envelope<BudgetChange>('PUT', `${p(project)}/settings/event-budget`, { body }),

  getTriageSettings: (project: string, o: Opt = {}) => envelope<TriageSettingsState>('GET', `${p(project)}/settings/triage`, o),
  putTriageSettings: (project: string, body: TriageSettingsValue) => envelope<TriageSettingsChange>('PUT', `${p(project)}/settings/triage`, { body }),
  issueTriageRuns: (project: string, issue: string, o: Opt = {}) => envelope<TriageRuns>('GET', `${p(project)}/issues/${seg(issue)}/triage`, o),

  applyUndo,
};
