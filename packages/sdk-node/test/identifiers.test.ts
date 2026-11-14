/**
 * Every identifier this SDK generates must reach the server as it was generated: the scrubber
 * (wire-v1 §10) runs in the SDK and again in the server, and an id it rewrites stops identifying.
 * The ids here are produced by the real code paths (processor wrapper, monitor check-ins, client)
 * for job ids and timestamps of the kinds applications really use, then scrubbed a second time
 * the way the server does.
 */
import { afterEach, describe, expect, it } from 'vitest';
import { getClient, scrubEvent, scrubText, track, type ArgusEvent } from '@getargus/core';
import { executionId, instrumentWorker, wrapProcessor, type JobLike } from '../src/bullmq';
import { CHECKIN_EVENT_NAME, checkIn } from '../src/index';
import { makeClient } from './util';
import { EventEmitter } from 'node:events';

afterEach(() => getClient()?.close());

/** Deterministic: the same ids on every run. */
function rng(seed: number): () => number {
  let s = seed;
  return () => {
    s ^= s << 13;
    s ^= s >>> 17;
    s ^= s << 5;
    return s >>> 0;
  };
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const EXECUTION = /^ex1[a-p]{32}$/;

/** What the server does on receipt: the same rules once more. Must change nothing. */
const rescrubbed = (e: ArgusEvent): ArgusEvent => scrubEvent(JSON.parse(JSON.stringify(e)) as ArgusEvent);

describe('SDK-generated identifiers survive both scrubbers', () => {
  it('BullMQ execution identity, whatever the job id and creation time look like', async () => {
    const { events } = makeClient();
    const worker = new EventEmitter();
    instrumentWorker(worker);
    const next = rng(0x5eed);
    const ms = (): number => 1_600_000_000_000 + (next() % 400_000) * 1_000_000 + (next() % 1_000_000);
    // Job ids as applications and BullMQ itself choose them.
    const jobIds: (() => string)[] = [
      () => String(1 + (next() % 5_000_000)), // BullMQ's default: a counter
      () => String(ms()), // a timestamp
      () => `repeat:${(next() % 0xffff).toString(16)}:${ms()}`, // BullMQ repeatable job
      () => `0532${String(1_000_000 + (next() % 9_000_000))}`, // a phone number as de-duplication id
      () => `user${next() % 1000}@example.com`,
      () => '10000000146', // a valid identity number
      () => `order-${ms()}-${next() % 10}`,
    ];
    const jobs: JobLike[] = [];
    for (let i = 0; i < 700; i++) {
      jobs.push({ id: jobIds[i % jobIds.length]!(), name: 'send', queueName: 'mail', queueQualifiedName: 'bull:mail', attemptsMade: 0, timestamp: ms(), opts: { attempts: 1, repeat: { every: 60_000 } } });
    }
    const processor = wrapProcessor(async () => Promise.reject(new Error('smtp down')), { monitor: true });
    for (const job of jobs) {
      await processor(job).catch(() => undefined);
      job.attemptsMade = 1;
      job.finishedOn = Date.now();
      worker.emit('failed', job, new Error('smtp down'), 'active');
    }
    const all = await events();
    const expected = new Set(jobs.map((j) => executionId(j, 'bull:mail')));
    expect(expected.size).toBe(new Set(jobs.map((j) => `${j.id}|${j.timestamp}`)).size); // one id per execution, no collisions

    let jobIdsRewritten = 0;
    let legacyRewritten = 0;
    const byExecution = new Map<string, Set<string>>();
    for (const e of all) {
      const a = (e.attributes ?? {}) as Record<string, unknown>;
      if (a.execution_id === undefined) continue;
      expect(a.execution_id).toMatch(EXECUTION);
      expect(expected.has(a.execution_id as string)).toBe(true);
      expect(rescrubbed(e)).toEqual(e);
      if (e.name === CHECKIN_EVENT_NAME) expect(a.check_in_id).toBe(a.execution_id);
      if (typeof a.job_id === 'string' && /\[(card|phone|tckn|email)\]/.test(a.job_id)) jobIdsRewritten++;
      (byExecution.get(a.execution_id as string) ?? byExecution.set(a.execution_id as string, new Set()).get(a.execution_id as string)!).add(`${e.kind}:${e.name}`);
    }
    // Every execution reported its attempt span, its error, the exhausted retries and its check-ins.
    expect(byExecution.size).toBe(expected.size);
    for (const names of byExecution.values()) {
      expect([...names].sort()).toEqual(['domain:bullmq.job.retries_exhausted', 'error:bullmq.job.attempt_failed', `health:${CHECKIN_EVENT_NAME}`, 'span:bullmq.mail.process']);
    }
    // The scrubber was really at work on this data: application-chosen job ids are free text and
    // many were redacted — which is exactly why the execution id carries nothing of them.
    expect(jobIdsRewritten).toBeGreaterThan(300);
    // And the format of published SDKs before 0.6.0-rc.2 (`@getargus/node` up to 0.3.0) would have lost about one identity in ten of plain counters.
    for (const j of jobs) if (/^\d{1,7}$/.test(j.id!) && scrubText(`${j.id}@${j.timestamp}`) !== `${j.id}@${j.timestamp}`) legacyRewritten++;
    expect(legacyRewritten).toBeGreaterThan(0);
  });

  it('monitor check-in ids: generated ones are UUIDs, and a run id chosen by the job is an identifier at that position only', async () => {
    const { events } = makeClient();
    const next = rng(0xc0ffee);
    const chosen: string[] = ['1763028000000', '10000000146', '05321234567', '4111111111111111'];
    for (let i = 0; i < 300; i++) chosen.push(String(1_600_000_000_000 + (next() % 400_000) * 1_000_000 + (next() % 1_000_000)));
    for (const id of chosen) {
      expect(checkIn('nightly-report', 'ok', { checkInId: id })).toBe(id);
      track('report.built', { check_in_id: id });
    }
    for (let i = 0; i < 300; i++) expect(checkIn('nightly-report', 'in_progress')).toMatch(UUID);
    const all = await events();
    const checkIns = all.filter((e) => e.name === CHECKIN_EVENT_NAME);
    expect(checkIns.slice(0, chosen.length).map((e) => (e.attributes as { check_in_id: string }).check_in_id)).toEqual(chosen);
    for (const e of checkIns) expect(rescrubbed(e)).toEqual(e);
    // The same key on an application event is the application's own text, scrubbed as such.
    const tracked = all.filter((e) => e.name === 'report.built').map((e) => (e.attributes as { check_in_id: string }).check_in_id);
    expect(tracked.slice(0, 4)).toEqual(['[card]', '[tckn]', '[phone]', '[card]']);
    expect(tracked.filter((v) => v === '[card]').length).toBeGreaterThan(10);
  });

  it('ids of the client itself (event, runtime, process run, capture, trace, span) are UUIDs or validated hex fields', async () => {
    const { client, events } = makeClient({ processRunId: '11111111-2222-4333-8444-555555555555' });
    for (let i = 0; i < 200; i++) client.captureException(new Error(`failure ${i}`), { traceId: client.ids.traceId(), spanId: client.ids.spanId() });
    const all = await events();
    expect(all).toHaveLength(200);
    for (const e of all) {
      expect([e.event_id, e.runtime_id, e.process_run_id, e.exception!.capture_id].every((id) => UUID.test(id!))).toBe(true);
      expect(e.trace_id).toMatch(/^[0-9a-f]{32}$/);
      expect(e.span_id).toMatch(/^[0-9a-f]{16}$/);
      expect(rescrubbed(e)).toEqual(e);
    }
  });
});
