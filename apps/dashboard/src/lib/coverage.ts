import type { SessionSummary, TimelineCoverage, TimelineEvent } from '../api/types';

// Coverage of a session timeline: how much of what happened on the device is actually on screen.
// The server reports the facts (`coverage`) and prose (`warnings`); this module turns the facts
// into one verdict and a set of quantities the coverage panel can draw.

export type CoverageLevel = 'complete' | 'incomplete' | 'unknown';

export interface CoverageSegment {
  key: 'shown' | 'not_loaded' | 'missing';
  label: string;
  count: number;
}

export interface TimelineCoverageModel {
  level: CoverageLevel;
  headline: string;
  /** Events on screen. */
  shown: number;
  /** Events the server holds for the session (`events_received`), when known. */
  received: number | null;
  /** Received but not on screen yet (more pages). */
  notLoaded: number;
  /** Drops the SDK itself reported. */
  sdkDropped: number;
  /** Events implied by sequence numbers that never arrived (0 when not derivable). */
  sequenceGap: number;
  /** Lower bound of events that happened but are not stored: max(sdkDropped, sequenceGap). */
  missing: number;
  maxSequence: number | null;
  retentionDays: number | null;
  /** More pages exist on the server. */
  hasMore: boolean;
  /** Drawable breakdown; empty when nothing is known. */
  segments: CoverageSegment[];
  reasons: string[];
}

function num(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

export function timelineCoverage(
  coverage: TimelineCoverage | null | undefined,
  session: SessionSummary | null | undefined,
  shownCount: number,
  hasMore: boolean,
): TimelineCoverageModel {
  const c = coverage ?? {};
  const summaryMissing = c.session_summary === 'missing' || (!session && num(c.events_received) === null);
  const received = num(c.events_received) ?? (session ? num(session.event_count) : null);
  const sdkDropped = num(c.sdk_reported_dropped) ?? (session ? num(session.sdk_dropped) ?? 0 : 0);
  const maxSequence = num(c.max_sequence) ?? (session ? num(session.max_sequence) : null);
  const retentionDays = num(c.timeline_retention_days);

  // Sequences are 0-based per runtime: seeing sequence N means at least N + 1 events were created.
  const sequenceGap = received !== null && maxSequence !== null ? Math.max(0, maxSequence + 1 - received) : 0;
  const missing = Math.max(sdkDropped, sequenceGap);
  const notLoaded = received !== null ? Math.max(0, received - shownCount) : 0;

  const reasons: string[] = [];
  if (sdkDropped > 0) reasons.push(`The SDK reported dropping ${sdkDropped} ${sdkDropped === 1 ? 'event' : 'events'} (queue, quota or sampling).`);
  if (sequenceGap > 0) {
    reasons.push(`Sequence numbers reach ${maxSequence} but ${received} ${received === 1 ? 'event was' : 'events were'} received: at least ${sequenceGap} never arrived.`);
  }
  if (hasMore || notLoaded > 0) reasons.push('Not every received event is loaded yet. Load more to see the rest.');
  if (summaryMissing) reasons.push('There is no session summary yet, so drops and gaps cannot be assessed.');

  let level: CoverageLevel;
  let headline: string;
  if (summaryMissing) {
    level = 'unknown';
    headline = 'Coverage unknown';
  } else if (missing > 0) {
    level = 'incomplete';
    headline = `Incomplete: at least ${missing} ${missing === 1 ? 'event is' : 'events are'} missing`;
  } else {
    level = 'complete';
    headline = 'No drops or gaps reported';
  }

  const segments: CoverageSegment[] = [];
  if (!summaryMissing) {
    segments.push({ key: 'shown', label: 'Shown', count: shownCount });
    if (notLoaded > 0) segments.push({ key: 'not_loaded', label: 'Received, not loaded', count: notLoaded });
    if (missing > 0) segments.push({ key: 'missing', label: 'Never arrived', count: missing });
  }

  return { level, headline, shown: shownCount, received, notLoaded, sdkDropped, sequenceGap, missing, maxSequence, retentionDays, hasMore, segments, reasons };
}

// ---- gaps inside the loaded timeline ----------------------------------------------------------

export type TimelineRow =
  | { kind: 'event'; event: TimelineEvent; offsetMs: number }
  | { kind: 'gap'; key: string; missing: number; fromSequence: number; toSequence: number; runtimeId: string };

/**
 * Interleaves "N events missing here" markers into a loaded timeline.
 *
 * `sequence` is a strictly increasing per-runtime counter. For every runtime we look at the
 * sequences present in the loaded events; a hole between two present sequences is a gap, placed
 * before the event that follows it. Holes are judged on the set, not on arrival order, so events
 * that are merely out of order (client clock) do not create false gaps. Nothing is inferred
 * before a runtime's first loaded event or after its last: those may sit on another page or
 * belong to another session of the same runtime.
 */
export function buildTimelineRows(events: TimelineEvent[], startMs?: number | null): TimelineRow[] {
  const byRuntime = new Map<string, number[]>();
  for (const e of events) {
    if (typeof e.sequence !== 'number' || !e.runtime_id) continue;
    const list = byRuntime.get(e.runtime_id);
    if (list) list.push(e.sequence);
    else byRuntime.set(e.runtime_id, [e.sequence]);
  }
  // sequence -> previous present sequence, per runtime
  const previous = new Map<string, Map<number, number>>();
  for (const [runtime, seqs] of byRuntime) {
    const sorted = [...new Set(seqs)].sort((a, b) => a - b);
    const map = new Map<number, number>();
    for (let i = 1; i < sorted.length; i++) map.set(sorted[i]!, sorted[i - 1]!);
    previous.set(runtime, map);
  }

  const firstTime = events.length > 0 ? Date.parse(events[0]!.occurred_at) : NaN;
  const origin = typeof startMs === 'number' && Number.isFinite(startMs) ? Math.min(startMs, Number.isNaN(firstTime) ? startMs : firstTime) : firstTime;

  const rows: TimelineRow[] = [];
  for (const event of events) {
    if (typeof event.sequence === 'number' && event.runtime_id) {
      const prev = previous.get(event.runtime_id)?.get(event.sequence);
      if (prev !== undefined && event.sequence - prev > 1) {
        rows.push({
          kind: 'gap',
          key: `gap-${event.runtime_id}-${event.sequence}`,
          missing: event.sequence - prev - 1,
          fromSequence: prev,
          toSequence: event.sequence,
          runtimeId: event.runtime_id,
        });
      }
    }
    const t = Date.parse(event.occurred_at);
    rows.push({ kind: 'event', event, offsetMs: Number.isNaN(t) || Number.isNaN(origin) ? 0 : t - origin });
  }
  return rows;
}

export function countGapEvents(rows: TimelineRow[]): number {
  return rows.reduce((sum, r) => (r.kind === 'gap' ? sum + r.missing : sum), 0);
}
