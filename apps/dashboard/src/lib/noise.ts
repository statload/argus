// Plain sentences for the noise and budget controls (docs/adr/0041). The owner reads these, so no codes:
// every value a control can hold has one short sentence, and an unknown value is shown as it is.

import type { BudgetClass, BudgetStage, Delivery, EventBudget, HistoryRow, MuteBody } from '../api/noise';
import type { Json } from '../api/types';
import { fmtInt, shortTime } from './format';

const isObj = (v: Json | null | undefined): v is Record<string, Json> => typeof v === 'object' && v !== null && !Array.isArray(v);

/** Who made a change, as people read it: `user:owner@example.test` → owner@example.test. */
export function actorLabel(actor: string | null | undefined): string {
  if (!actor) return 'someone';
  if (actor === 'system') return 'Argus';
  const m = /^(user|key|session):(.+)$/.exec(actor);
  if (!m) return actor;
  return m[1] === 'key' ? 'an API key' : m[2]!;
}

// ---- mute -----------------------------------------------------------------------------------

export function muteText(m: MuteBody | null): string {
  if (!m) return 'Not muted: alerts are sent as usual.';
  const ends: string[] = [];
  if (m.until) ends.push(`on ${shortTime(m.until)}`);
  if (m.until_regression) ends.push('when it comes back after being resolved');
  if (m.until_more_people) ends.push(`when ${fmtInt(m.until_more_people)} more ${m.until_more_people === 1 ? 'person is' : 'people are'} affected`);
  return `Muted until ${ends.length ? ends.join(', or ') : 'an end the server did not name'}${m.reason ? ` (why: ${m.reason})` : ''}.`;
}

export const MUTE_DURATIONS: Array<{ value: string; label: string; ms: number }> = [
  { value: '1h', label: 'for 1 hour', ms: 3_600_000 },
  { value: '1d', label: 'for 1 day', ms: 86_400_000 },
  { value: '7d', label: 'for 1 week', ms: 7 * 86_400_000 },
  { value: '30d', label: 'for 30 days', ms: 30 * 86_400_000 },
];

// ---- sampling -------------------------------------------------------------------------------

export function samplingText(s: { keep_per_hour: number } | null): string {
  if (!s) return 'Every event of this issue is kept whole.';
  return `The first ${fmtInt(s.keep_per_hour)} ${s.keep_per_hour === 1 ? 'event' : 'events'} of each hour are kept whole; the rest are only counted.`;
}

// ---- delivery -------------------------------------------------------------------------------

export function minutesText(n: number): string {
  if (n % 1440 === 0) return n === 1440 ? 'day' : `${n / 1440} days`;
  if (n % 60 === 0) return n === 60 ? 'hour' : `${n / 60} hours`;
  return `${n} minutes`;
}

export function deliveryText(d: Delivery | null | undefined): string {
  if (!d || (!d.digest_minutes && !d.quiet_hours)) return 'Sent at once.';
  const parts: string[] = [];
  if (d.digest_minutes) parts.push(`Collected into one message every ${minutesText(d.digest_minutes)}.`);
  if (d.quiet_hours) {
    const q = d.quiet_hours;
    parts.push(`Nothing is sent from ${q.start} to ${q.end} (${q.timezone}); what arrives then is sent as one message when the quiet time ends.${q.urgent_bypass ? ' Urgent issues still go out at once.' : ''}`);
  }
  return parts.join(' ');
}

export const DIGEST_CHOICES: Array<{ value: number | null; label: string }> = [
  { value: null, label: 'Send each alert at once' },
  { value: 15, label: 'One message every 15 minutes' },
  { value: 30, label: 'One message every 30 minutes' },
  { value: 60, label: 'One message every hour' },
  { value: 180, label: 'One message every 3 hours' },
  { value: 360, label: 'One message every 6 hours' },
  { value: 1440, label: 'One message a day' },
];

/** The viewer's own time zone, the default of a new quiet-hours setting. */
export function localTimezone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
}

// ---- event budget ---------------------------------------------------------------------------

export function budgetText(b: EventBudget | null): string {
  if (!b) return 'No event budget: Argus stores everything the other limits let through.';
  return `At most ${fmtInt(b.max_events)} events a ${b.period === 'month' ? 'month' : 'day'}.`;
}

export const STAGE_TEXT: Record<BudgetStage, string> = {
  normal: 'Below 80 % of the budget: everything is stored.',
  shedding_low: 'Over 80 % of the budget: network requests, page changes, app lifecycle and debug events are no longer stored. Errors, crashes and sessions are.',
  timeline_off: 'The budget is used up: only errors, crashes, sessions and SDK health reports are stored until the period ends.',
};
export const stageText = (s: string): string => STAGE_TEXT[s as BudgetStage] ?? s;

const CLASS_KINDS: Record<string, string> = {
  low: 'network requests, page and screen changes, app lifecycle, plain health events and anything at debug level',
  normal: 'business steps and server spans',
  session: 'sessions',
  error: 'errors',
  crash: 'crashes',
};

/** One sentence per class: what is not stored from when, or that it is always kept. */
export function classText(c: BudgetClass): string {
  const what = CLASS_KINDS[c.class] ?? c.kinds.join(', ');
  const cap = what.charAt(0).toUpperCase() + what.slice(1);
  if (c.dropped_from === null) return `${cap}: always kept${c.class === 'session' ? ' (release health counts them)' : ''}.`;
  if (c.dropped_from >= 1) return `${cap}: not stored once the budget is used up.`;
  return `${cap}: not stored from ${Math.round(c.dropped_from * 100)} % of the budget.`;
}

// ---- triage ---------------------------------------------------------------------------------

export const usd = (cents: number): string => `${(cents / 100).toLocaleString('en-US', { style: 'currency', currency: 'USD', minimumFractionDigits: cents % 100 === 0 ? 0 : 2 })}`;
export const usdAmount = (v: number): string => v.toLocaleString('en-US', { style: 'currency', currency: 'USD', minimumFractionDigits: 2 });

export const TRIAGE_ONCE = 'Argus runs triage on its own at most once per issue, including issues later split from it, so a problem that comes back costs nothing more; a re-run you start by hand is always possible and is labelled “manual”.';

export function triageText(s: { enabled: boolean; model: string; monthly_budget_usd_cents: number } | null): string {
  if (!s) return 'Triage settings not set.';
  return `${s.enabled ? 'On' : 'Off'}, model ${s.model}, at most ${usd(s.monthly_budget_usd_cents)} a month.`;
}

// ---- history --------------------------------------------------------------------------------

export type ControlKind = 'mute' | 'sampling' | 'delivery' | 'budget' | 'triage';

/** The value of a history row (or `previous`) as a sentence. */
export function valueText(kind: ControlKind, v: Json | null | undefined): string {
  switch (kind) {
    case 'mute': return isObj(v) ? muteText(v as unknown as MuteBody) : 'Not muted.';
    case 'sampling': return isObj(v) && typeof v.keep_per_hour === 'number' ? samplingText({ keep_per_hour: v.keep_per_hour }) : 'Every event kept whole.';
    case 'delivery': return deliveryText(isObj(v) ? (v as unknown as Delivery) : null);
    case 'budget': return isObj(v) && typeof v.max_events === 'number' ? budgetText(v as unknown as EventBudget) : 'No event budget.';
    case 'triage': return isObj(v) && typeof v.model === 'string' ? triageText(v as unknown as { enabled: boolean; model: string; monthly_budget_usd_cents: number }) : 'Triage off (the defaults).';
  }
}

export function historyText(kind: ControlKind, row: HistoryRow): string {
  const who = row.cause === 'automatic' ? 'Argus' : actorLabel(row.actor);
  return `${who}: ${valueText(kind, row.value)}`;
}

/** The view's history rows name their control (`noise_settings_history.control`). */
export const CONTROL_KIND: Record<string, ControlKind> = { issue_mute: 'mute', issue_sampling: 'sampling', rule_delivery: 'delivery', event_budget: 'budget', triage: 'triage' };
export const CONTROL_LABEL: Record<string, string> = {
  issue_mute: 'Issue alerts', issue_sampling: 'Issue sampling', rule_delivery: 'Alert rule timing', event_budget: 'Event budget', triage: 'Triage',
};

// ---- the view -------------------------------------------------------------------------------

/** Why an event was left out, in words; an unknown code is shown with spaces. */
export const DROP_WORDS: Record<string, string> = {
  quota_exceeded: 'over a limit per minute', sampled: 'left out by sampling', queue_overflow: 'the app’s queue was full', rate_limited: 'sent too fast',
  network: 'could not be sent', too_large: 'too large', consent: 'no consent', disabled: 'SDK switched off', budget: 'over the event budget',
  invalid: 'not valid', expired: 'too old', beforeSend: 'removed by the app', before_send: 'removed by the app',
};
export const dropWords = (code: string): string => DROP_WORDS[code] ?? code.replace(/_/g, ' ');

export const SUGGESTION_KIND: Record<string, string> = {
  sample_noisy_issue: 'Store fewer copies', mute_ignored_issue: 'Pause alerts', lower_issue_sampling: 'Store fewer copies',
  raise_rule_min_priority: 'Fewer alerts', digest_busy_rule: 'Collect alerts', raise_event_budget: 'Budget', raise_error_quota: 'Limit', raise_artifact_quota: 'Storage', raise_triage_budget: 'Triage cost',
};

/** "41 %" from a 0..1 share. */
export const pct = (share: number | null | undefined): string => (share === null || share === undefined ? '–' : `${Math.round(share * 100)} %`);
export const microUsd = (micro: number): string => usdAmount(micro / 1_000_000);
