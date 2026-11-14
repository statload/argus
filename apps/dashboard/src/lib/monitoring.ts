// Plain words for the release monitoring check (docs/adr/0038). The owner reads these: no codes, short
// sentences. An unknown state or part is shown as the server named it, never hidden and never as "ok".

import type { MonitoringApp, MonitoringPart } from '../api/monitoring';
import { parseTime } from './format';
import type { Tone } from './frames';

export const MONITORING_STATE_LABEL: Record<string, string> = {
  proven: 'Monitoring proven',
  partly: 'Partly proven',
  not_proven: 'Not proven',
  no_traffic: 'No traffic yet',
};
export const MONITORING_STATE_HELP: Record<string, string> = {
  proven: 'Argus has proof that this app’s errors reach it, readable.',
  partly: 'Errors arrive, but some of the proof is missing.',
  not_proven: 'Argus has no proof that it receives this app’s errors.',
  no_traffic: 'Nobody has used this release yet, so nothing can be proven.',
};
export const monitoringTone = (state: string): Tone => (state === 'proven' ? 'good' : state === 'partly' ? 'warn' : state === 'not_proven' ? 'bad' : 'neutral');
export const monitoringStateLabel = (state: string | null | undefined): string => (state ? MONITORING_STATE_LABEL[state] ?? state.replace(/_/g, ' ') : 'Not checked yet');

export const PART_LABEL: Record<string, string> = {
  events: 'Events from this release arrive',
  sdk_health: 'The Argus SDK in the app reports that it works',
  symbols: 'Stack traces are readable (files of this exact build are uploaded)',
  trace_link: 'App requests are linked to the backend',
  expected_kinds: 'The same kinds of data arrive as from the previous release',
  not_silenced: 'Nothing switches monitoring off (consent, sampling, settings)',
  canary: 'A test error from this build arrived',
};
export const partLabel = (id: string): string => PART_LABEL[id] ?? id.replace(/_/g, ' ');

export const PART_STATUS_LABEL: Record<string, string> = { proven: 'Proven', missing: 'Missing', unknown: 'Not known yet', not_applicable: 'Not needed' };
export const partTone = (status: string): Tone => (status === 'proven' ? 'good' : status === 'missing' ? 'bad' : status === 'unknown' ? 'warn' : 'neutral');

/** Said when the server sent no sentence of its own. */
const FALLBACK_REASON: Record<string, string> = {
  events: 'No event of this release has arrived from this app.',
  sdk_health: 'The SDK in this release has not reported that it works.',
  symbols: 'Argus cannot turn this build’s stack traces into file names and lines.',
  trace_link: 'No request of this app was seen arriving at the backend.',
  expected_kinds: 'Some kinds of data the previous release sent do not arrive from this one.',
  not_silenced: 'A setting may keep the app from sending anything.',
  canary: 'No test error from this build has arrived.',
};
const FALLBACK_FIX: Record<string, string> = {
  events: 'Check that this build has the Argus key and release name set, then run `argus-build verify` for this release.',
  sdk_health: 'Ask a developer to check the Argus setup in the app (`argus-build doctor`).',
  symbols: 'Upload the build’s files with `argus-build upload` in the build step of this release.',
  trace_link: 'Ask a developer to turn on request linking in the app and the backend.',
  expected_kinds: 'Ask a developer whether the change in this release stopped sending them on purpose.',
  not_silenced: 'Check the consent, sampling and intake settings for this app.',
  canary: 'Run `argus-build verify --release` for this release in the build step.',
};
/** Missing, not known yet, or a status this dashboard does not know: none of them is proof. */
export const isNotProven = (p: MonitoringPart): boolean => p.status !== 'proven' && p.status !== 'not_applicable';
export const partReason = (p: MonitoringPart): string => p.reason ?? FALLBACK_REASON[p.id] ?? (p.status === 'unknown' ? 'Argus has no proof of this yet.' : 'This part is not proven.');
export const partFix = (p: MonitoringPart): string | null => p.fix ?? FALLBACK_FIX[p.id] ?? null;

/** Missing parts first, then the ones not known yet; proven and not-needed parts apart. */
export function splitParts(parts: MonitoringPart[]): { open: MonitoringPart[]; proven: MonitoringPart[]; notNeeded: MonitoringPart[] } {
  const open = parts.filter(isNotProven).sort((a, b) => Number(b.status === 'missing') - Number(a.status === 'missing'));
  return { open, proven: parts.filter((p) => p.status === 'proven'), notNeeded: parts.filter((p) => p.status === 'not_applicable') };
}

/** An app that has traffic but whose monitoring is not (fully) proven: what the Today line warns about. */
export const isUnprovenLive = (a: MonitoringApp): boolean => (a.state === 'not_proven' || a.state === 'partly') && Boolean(a.live_since);

/** "40 minutes", "3 hours", "2 days": how long a release has been live. */
export function liveFor(iso: string | null | undefined, now: number = Date.now()): string | null {
  const t = parseTime(iso);
  if (t === null) return null;
  const minutes = Math.max(0, Math.floor((now - t) / 60_000));
  const unit = (n: number, one: string) => `${n} ${n === 1 ? one : `${one}s`}`;
  if (minutes < 1) return 'less than a minute';
  if (minutes < 120) return unit(minutes, 'minute');
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return unit(hours, 'hour');
  return unit(Math.floor(hours / 24), 'day');
}
