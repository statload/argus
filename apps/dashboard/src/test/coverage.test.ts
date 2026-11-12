import { describe, expect, it } from 'vitest';
import { api } from '../api';
import type { SessionSummary, TimelineEvent } from '../api/types';
import { buildTimelineRows, countGapEvents, timelineCoverage } from '../lib/coverage';
import { SESSION } from '../mock/fixtures';

const session = (over: Partial<SessionSummary> = {}): SessionSummary => ({
  session_id: 's', started_at: '2026-11-12T10:00:00.000Z', last_seen_at: '2026-11-12T10:05:00.000Z', platform: 'ios', release: null, environment: null,
  subject_id: null, event_count: 10, error_count: 0, crashed: false, sdk_dropped: 0, max_sequence: 9, ...over,
});
const ev = (seq: number | undefined, runtime: string | undefined, atMs: number, id = `${runtime}-${seq}-${atMs}`): TimelineEvent => ({
  event_id: id, kind: 'domain', occurred_at: new Date(Date.parse('2026-11-12T10:00:00.000Z') + atMs).toISOString(), sequence: seq, runtime_id: runtime,
});

describe('timelineCoverage', () => {
  it('is complete when nothing was dropped and sequences are contiguous', () => {
    const m = timelineCoverage({ returned: 10, events_received: 10, sdk_reported_dropped: 0, max_sequence: 9, timeline_retention_days: 14 }, session(), 10, false);
    expect(m).toMatchObject({ level: 'complete', missing: 0, sequenceGap: 0, notLoaded: 0, retentionDays: 14 });
    expect(m.segments.map((s) => s.key)).toEqual(['shown']);
    expect(m.reasons).toEqual([]);
  });

  it('is incomplete when the SDK reported drops', () => {
    const m = timelineCoverage({ events_received: 14, sdk_reported_dropped: 7, max_sequence: 20 }, session({ event_count: 14, sdk_dropped: 7, max_sequence: 20 }), 14, false);
    expect(m.level).toBe('incomplete');
    expect(m.missing).toBe(7);
    expect(m.headline).toBe('Incomplete: at least 7 events are missing');
    expect(m.segments).toEqual([{ key: 'shown', label: 'Shown', count: 14 }, { key: 'missing', label: 'Never arrived', count: 7 }]);
  });

  it('detects a sequence gap the SDK did not report', () => {
    const m = timelineCoverage({ events_received: 50, sdk_reported_dropped: 0, max_sequence: 61 }, session({ event_count: 50, max_sequence: 61 }), 50, false);
    expect(m).toMatchObject({ level: 'incomplete', sdkDropped: 0, sequenceGap: 12, missing: 12 });
    expect(m.reasons.join(' ')).toMatch(/at least 12 never arrived/);
  });

  it('uses the larger of reported drops and the sequence gap, not their sum', () => {
    const m = timelineCoverage({ events_received: 10, sdk_reported_dropped: 3, max_sequence: 19 }, null, 10, false);
    expect(m.missing).toBe(10);
  });

  it('is unknown when there is no session summary', () => {
    const m = timelineCoverage({ returned: 3, session_summary: 'missing' }, null, 3, false);
    expect(m.level).toBe('unknown');
    expect(m.segments).toEqual([]);
    expect(m.received).toBeNull();
  });

  it('separates "received but not loaded yet" from "never arrived"', () => {
    const m = timelineCoverage({ events_received: 450, sdk_reported_dropped: 0, max_sequence: 449 }, session({ event_count: 450, max_sequence: 449 }), 200, true);
    expect(m.level).toBe('complete');
    expect(m.notLoaded).toBe(250);
    expect(m.segments.map((s) => [s.key, s.count])).toEqual([['shown', 200], ['not_loaded', 250]]);
    expect(m.reasons.join(' ')).toMatch(/Load more/);
  });

  it('falls back to the session row when coverage is empty, and survives garbage', () => {
    expect(timelineCoverage({}, session({ sdk_dropped: 2 }), 10, false)).toMatchObject({ level: 'incomplete', missing: 2, received: 10 });
    expect(timelineCoverage(undefined, undefined, 0, false).level).toBe('unknown');
    expect(timelineCoverage({ events_received: 'x' as unknown as number, max_sequence: null }, session(), 10, false).level).toBe('complete');
  });

  it('singular wording', () => {
    expect(timelineCoverage({ events_received: 1, sdk_reported_dropped: 1, max_sequence: 1 }, null, 1, false).headline).toBe('Incomplete: at least 1 event is missing');
  });
});

describe('buildTimelineRows', () => {
  it('inserts a gap marker where a runtime skips sequence numbers', () => {
    const rows = buildTimelineRows([ev(0, 'r', 0), ev(1, 'r', 100), ev(5, 'r', 900), ev(6, 'r', 950)]);
    expect(rows.map((r) => r.kind)).toEqual(['event', 'event', 'gap', 'event', 'event']);
    expect(rows[2]).toMatchObject({ kind: 'gap', missing: 3, fromSequence: 1, toSequence: 5, runtimeId: 'r' });
    expect(countGapEvents(rows)).toBe(3);
  });

  it('does not invent gaps for out-of-order events', () => {
    const rows = buildTimelineRows([ev(0, 'r', 0), ev(2, 'r', 100), ev(1, 'r', 150), ev(3, 'r', 200)]);
    expect(rows.every((r) => r.kind === 'event')).toBe(true);
  });

  it('tracks each runtime separately', () => {
    const rows = buildTimelineRows([ev(0, 'a', 0), ev(40, 'b', 10), ev(1, 'a', 20), ev(41, 'b', 30), ev(44, 'b', 40)]);
    const gaps = rows.filter((r) => r.kind === 'gap');
    expect(gaps).toHaveLength(1);
    expect(gaps[0]).toMatchObject({ runtimeId: 'b', missing: 2 });
  });

  it('infers nothing before the first loaded sequence or for events without one', () => {
    const rows = buildTimelineRows([ev(17, 'r', 0), ev(undefined, undefined, 50, 'crash'), ev(18, 'r', 100)]);
    expect(rows.every((r) => r.kind === 'event')).toBe(true);
  });

  it('computes offsets from the session start', () => {
    const rows = buildTimelineRows([ev(0, 'r', 500), ev(1, 'r', 1500)], Date.parse('2026-11-12T10:00:00.000Z'));
    expect(rows.map((r) => r.kind === 'event' && r.offsetMs)).toEqual([500, 1500]);
    // an event stamped before the recorded session start must not get a misleading origin
    const early = buildTimelineRows([ev(0, 'r', -200), ev(1, 'r', 300)], Date.parse('2026-11-12T10:00:00.000Z'));
    expect(early.map((r) => r.kind === 'event' && r.offsetMs)).toEqual([0, 500]);
  });

  it('handles an empty timeline', () => {
    expect(buildTimelineRows([])).toEqual([]);
  });
});

describe('fixture session with drops', () => {
  it('locates every missing event of the session', async () => {
    const env = await api.sessionTimeline('atlas', SESSION.iosDrops);
    const rows = buildTimelineRows(env.data.events, Date.parse(env.data.session!.started_at));
    const model = timelineCoverage(env.coverage, env.data.session, env.data.events.length, env.next_cursor !== null);
    expect(model).toMatchObject({ level: 'incomplete', received: 14, sdkDropped: 7, sequenceGap: 7, missing: 7 });
    expect(countGapEvents(rows)).toBe(7);
    expect(rows.filter((r) => r.kind === 'gap').map((r) => r.kind === 'gap' && [r.fromSequence, r.toSequence])).toEqual([[5, 10], [12, 16]]);
    expect(env.warnings.some((w) => w.includes('dropping 7 events'))).toBe(true);
  });

  it('a complete session has no gaps', async () => {
    const env = await api.sessionTimeline('atlas', SESSION.web);
    expect(timelineCoverage(env.coverage, env.data.session, env.data.events.length, false).level).toBe('complete');
    expect(countGapEvents(buildTimelineRows(env.data.events))).toBe(0);
  });
});
