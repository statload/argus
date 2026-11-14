// Issue priority in plain words (docs/adr/0037). The server decides the level and writes the
// sentences; the dashboard only names the levels and picks a calm tone for each.

import type { IssuePriority, PriorityLevel } from '../api/types';
import type { Tone } from './frames';

export const PRIORITY_LEVELS: PriorityLevel[] = ['urgent', 'high', 'medium', 'low'];
export const PRIORITY_LABEL: Record<PriorityLevel, string> = { urgent: 'Urgent', high: 'High', medium: 'Medium', low: 'Low' };
export const PRIORITY_TONE: Record<PriorityLevel, Tone> = { urgent: 'bad', high: 'warn', medium: 'info', low: 'neutral' };
export const PRIORITY_MEANS: Record<PriorityLevel, string> = {
  urgent: 'People cannot do what the app is for, or it dies for many: look now.',
  high: 'Someone should look today.',
  medium: 'Real and recurring: worth a slot this week.',
  low: 'Seen rarely, fading, or expected by the app.',
};

/** Reason codes the list and the issue page do not repeat as separate lines (the summary says them). */
const QUIET_CODES = new Set(['users']);

export function supportingReasons(p: IssuePriority | null | undefined) {
  return (p?.reasons ?? []).slice(1).filter((r) => !QUIET_CODES.has(r.code));
}

/** "impact may be larger than shown": the server's own sentence, when it said so. */
export function uncertaintyText(p: IssuePriority | null | undefined): string | null {
  const r = p?.reasons?.find((x) => x.code === 'impact_may_be_larger');
  return r ? r.text : p?.facts?.uncertain ? 'Impact may be larger than shown.' : null;
}
