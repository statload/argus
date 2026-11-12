import { describe, expect, it } from 'vitest';
import { api } from '../api';
import type { TraceSpan } from '../api/types';
import { axisTicks, buildWaterfall } from '../lib/trace';
import { TRACE_ID } from '../mock/fixtures';

const span = (id: string, atMs: number, duration: number | undefined, over: Partial<TraceSpan> = {}): TraceSpan => ({
  event_id: id, kind: 'span', name: id, span_id: id, occurred_at: new Date(1_800_000_000_000 + atMs).toISOString(), duration_ms: duration, platform: 'node', events: [], children: [], ...over,
});

describe('buildWaterfall', () => {
  it('flattens depth-first with offsets from the earliest span', () => {
    const tree = [span('root', 0, 400, { platform: 'ios', children: [span('b', 300, 50), span('a', 20, 200, { children: [span('a1', 30, 10)] })] })];
    const wf = buildWaterfall(tree);
    expect(wf.rows.map((r) => [r.span.event_id, r.depth, r.startMs])).toEqual([['root', 0, 0], ['a', 1, 20], ['a1', 2, 30], ['b', 1, 300]]);
    expect(wf.totalMs).toBe(400);
    expect(wf.rows[0]!.side).toBe('client');
    expect(wf.rows[1]!.side).toBe('server');
  });

  it('flags missing parents and errors', () => {
    const wf = buildWaterfall([
      span('ok', 0, 10),
      span('orphan', 500, 20, { missing_parent: true, parent_span_id: 'gone' }),
      span('bad', 5, 5, { outcome: 'error' }),
      span('carrier', 6, 5, { events: [{ event_id: 'e', kind: 'error', occurred_at: new Date(1_800_000_000_008).toISOString() }] }),
      span('status', 7, 5, { span: { status: 'error' } }),
    ]);
    expect(wf.missingParents).toBe(1);
    expect(wf.rows.find((r) => r.span.event_id === 'orphan')!.missingParent).toBe(true);
    expect(wf.rows.filter((r) => r.isError).map((r) => r.span.event_id).sort()).toEqual(['bad', 'carrier', 'status']);
    expect(wf.rows.find((r) => r.span.event_id === 'carrier')!.errorEvents).toHaveLength(1);
    expect(wf.totalMs).toBe(520);
  });

  it('prefers span.start over occurred_at and tolerates a missing duration', () => {
    const wf = buildWaterfall([span('a', 100, undefined, { span: { start: new Date(1_800_000_000_000).toISOString() } }), span('b', 50, 10)]);
    expect(wf.rows.map((r) => [r.span.event_id, r.startMs, r.hasDuration])).toEqual([['a', 0, false], ['b', 50, true]]);
  });

  it('handles an empty trace', () => {
    expect(buildWaterfall([])).toMatchObject({ rows: [], totalMs: 1, startAt: null });
  });
});

describe('axisTicks', () => {
  it('produces round ticks that cover the extent', () => {
    expect(axisTicks(412)).toEqual([0, 200, 400]);
    expect(axisTicks(1)).toEqual([0, 0.5, 1]);
    expect(axisTicks(0)).toEqual([0]);
  });
});

describe('fixture trace', () => {
  it('has a client root, a node subtree, an orphan span and an unattached event', async () => {
    const env = await api.getTrace('atlas', TRACE_ID);
    const wf = buildWaterfall(env.data.spans);
    expect(env.coverage).toMatchObject({ spans: 8, missing_parents: 1 });
    expect(wf.rows[0]).toMatchObject({ depth: 0, side: 'client' });
    expect(wf.rows.filter((r) => r.side === 'server')).toHaveLength(7);
    expect(wf.missingParents).toBe(1);
    expect(wf.rows.find((r) => r.missingParent)!.span.name).toBe('queue.process offer-audit');
    expect(wf.rows.find((r) => r.span.name === 'trpc.offer.submit')!.errorEvents).toHaveLength(1);
    expect(env.data.unattached_events.map((e) => e.name ?? e.kind)).toContain('offer.submit.failed');
    expect(env.warnings.some((w) => w.includes('reference a parent that was not received'))).toBe(true);
  });
});
