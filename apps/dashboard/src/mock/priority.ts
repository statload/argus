// Mock priorities of the fixture issues (docs/adr/0037), worded the way the server words them
// (crates/domain/src/priority.rs): the deciding reason first, then supporting facts, then what is
// uncertain. Resolved issues have none.

import type { IssuePriority, PriorityFacts, PriorityLevel, PriorityReason } from '../api/types';
import { ISSUE, REL, ago } from './fixtures';

const HOUR = 3_600_000;
const reason = (code: string, text: string, value: PriorityReason['value'] = null): PriorityReason => ({ code, text, value });

function p(level: PriorityLevel, sinceAgo: number, reasons: PriorityReason[], facts: PriorityFacts): IssuePriority {
  return {
    level, summary: `${reasons[0]!.text}.`, reasons, since: ago(sinceAgo), assessed_at: ago(2 * 60_000), rule_version: 1, pending: false,
    facts: { breaks_flow: false, breaks_critical_flow: false, new_in_release: null, regressed: false, has_suspect: false, suspect_owner: null, evidence_limit: 'high',
             has_triage: false, fix_attempts: 0, growth: 'flat', uncertain: false, ...facts },
  };
}

const PRIORITIES: Record<string, IssuePriority> = {
  [ISSUE.webType]: p('urgent', 20 * HOUR, [
    reason('critical_flow_broken', `611 users could not finish offer.submit (a critical flow) since release ${REL.web}`, { flow: 'offer.submit', critical: true, users: 611, runs: 640 }),
    reason('users', '611 users affected in the last 7 days (903 sessions, 1284 occurrences)', { users: 611, basis: 'subjects' }),
    reason('release', `New in release ${REL.web}`, { release: REL.web, verdict: 'introduced', latest: true }),
  ], { kind: 'error', users: 611, basis: 'subjects', breaks_flow: true, breaks_critical_flow: true, new_in_release: REL.web, has_suspect: true, suspect_owner: ['@shop/payments'], fix_attempts: 0 }),
  [ISSUE.iosCrash]: p('urgent', 6 * HOUR, [
    reason('crash_after_fix', 'The crash came back after fix #12, 19 users', { users: 19 }),
    reason('users', '19 users affected in the last 7 days (23 sessions, 23 occurrences)'),
  ], { kind: 'crash', users: 19, basis: 'subjects', regressed: true, fix_attempts: 1 }),
  [ISSUE.hermes]: p('high', 18 * HOUR, [
    reason('new_in_release', `New in release ${REL.mobile}, 97 users`, { users: 97 }),
    reason('users', '97 users affected in the last 7 days (141 sessions, 318 occurrences)'),
    reason('impact_may_be_larger', 'Impact may be larger than shown: telemetry was lost (sdk_spool_eviction)', { loss_gaps: ['sdk_spool_eviction'] }),
    reason('evidence_limit', 'Evidence limit low (artifact_missing): where in the code this fails is not known from the evidence; the level above does not depend on it', { level: 'low' }),
    reason('provisional', 'Grouped from unsymbolicated frames: unrelated errors may be counted together until the build\'s symbols arrive'),
  ], { kind: 'error', users: 97, basis: 'subjects', new_in_release: REL.mobile, evidence_limit: 'low', uncertain: true, has_triage: true }),
  [ISSUE.androidCrash]: p('high', 40 * HOUR, [
    reason('crash', 'Crash on Android for 58 users in the last 7 days', { users: 58 }),
    reason('users', '58 users affected in the last 7 days (76 sessions, 76 occurrences)'),
  ], { kind: 'crash', users: 58, basis: 'subjects' }),
  [ISSUE.anr]: p('high', 3 * 24 * HOUR, [
    reason('crash', 'Freeze (ANR) on Android for 9 users in the last 7 days', { users: 9 }),
    reason('users', '9 users affected in the last 7 days (11 sessions, 11 occurrences)'),
  ], { kind: 'anr', users: 9, basis: 'subjects' }),
  [ISSUE.monitorMissed]: p('high', 5 * HOUR, [reason('monitor_failing', 'A scheduled job missed or failed its check-in')], { kind: 'monitor' }),
  [ISSUE.monitorFailed]: p('high', 24 * 60_000, [reason('monitor_failing', 'A scheduled job missed or failed its check-in')], { kind: 'monitor' }),
  [ISSUE.chunk]: p('medium', 2 * 24 * HOUR, [
    reason('expected_widespread', '2204 users affected in the last 7 days', { users: 2204 }),
    reason('expected', 'Reported by the app as expected or handled (level warning or info): at most medium', { max: 'medium' }),
  ], { kind: 'error', users: 2204, basis: 'subjects' }),
};

/** The priority block of a mock issue in its current state. */
export function mockPriority(id: string, state: string): IssuePriority {
  const stored = PRIORITIES[id];
  if (state === 'resolved' || !stored) {
    return { level: null, summary: null, reasons: [], since: null, assessed_at: ago(2 * 60_000), rule_version: 1, pending: false, facts: {} };
  }
  return JSON.parse(JSON.stringify(stored)) as IssuePriority;
}

export const PRIORITY_RANK: Record<PriorityLevel, number> = { urgent: 3, high: 2, medium: 1, low: 0 };
export const rankOf = (p: IssuePriority | null | undefined): number => (p?.level ? PRIORITY_RANK[p.level] : -1);
