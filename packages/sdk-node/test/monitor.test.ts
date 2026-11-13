import { afterEach, describe, expect, it } from 'vitest';
import { executionId, wrapProcessor, type JobLike } from '../src/bullmq';
import { CHECKIN_EVENT_NAME, checkIn, monitor, monitorSlug } from '../src/index';
import { makeClient } from './util';

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => current?.client.close());
const fresh = (opts: Parameters<typeof makeClient>[0] = {}) => (current = makeClient(opts));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

const checkIns = async (events: () => Promise<Array<Record<string, unknown>>>) =>
  (await events()).filter((e) => e.name === CHECKIN_EVENT_NAME) as Array<{
    kind: string;
    level?: string;
    outcome?: string;
    duration_ms?: number;
    attributes: { monitor: string; status: string; check_in_id: string; schedule?: Record<string, unknown> } & Record<string, unknown>;
  }>;

describe('monitor()', () => {
  it('checks in in_progress then ok with the duration, one id for the run, and returns the value', async () => {
    const { events } = fresh();
    const result = await monitor('nightly-report', { cron: '0 3 * * *', timezone: 'Europe/Istanbul', graceSeconds: 120, maxRuntimeSeconds: 900 }, async () => {
      await sleep(15);
      return 42;
    });
    expect(result).toBe(42);
    const [start, end, ...rest] = await checkIns(events);
    expect(rest).toHaveLength(0);
    // The schedule must survive SDK scrubbing byte for byte: the server parses it.
    const schedule = { cron: '0 3 * * *', timezone: 'Europe/Istanbul', grace_seconds: 120, max_runtime_seconds: 900 };
    expect(start).toMatchObject({ kind: 'health', level: 'info', attributes: { monitor: 'nightly-report', status: 'in_progress', schedule } });
    expect(start!.duration_ms).toBeUndefined();
    expect(start!.outcome).toBeUndefined();
    expect(end).toMatchObject({ kind: 'health', level: 'info', outcome: 'ok', attributes: { monitor: 'nightly-report', status: 'ok', schedule } });
    expect(end!.duration_ms).toBeGreaterThanOrEqual(10);
    expect(end!.attributes.check_in_id).toBe(start!.attributes.check_in_id);
    expect(start!.attributes.check_in_id).toMatch(/^[A-Za-z0-9_-]{1,64}$/);
  });

  it('checks in error and re-throws the same error; sync functions and cron strings work', async () => {
    const { events } = fresh();
    const boom = new Error('disk full');
    await expect(
      monitor('backup', '*/5 * * * *', () => {
        throw boom;
      }),
    ).rejects.toBe(boom);
    const [start, end] = await checkIns(events);
    expect(start!.attributes).toMatchObject({ status: 'in_progress', schedule: { cron: '*/5 * * * *' } });
    expect(end).toMatchObject({ level: 'error', outcome: 'error', attributes: { status: 'error', check_in_id: start!.attributes.check_in_id } });
    expect(typeof end!.duration_ms).toBe('number');
    // The wrapper reports the run, it does not capture the exception a second time.
    expect((await events()).filter((e) => e.kind === 'error')).toHaveLength(0);
  });

  it('is never sampled out: a dropped check-in would be reported as a missed run', async () => {
    const { events } = fresh({ sampleRate: 0 });
    await monitor('heartbeat', { everySeconds: 60 }, () => undefined);
    const got = await checkIns(events);
    expect(got.map((e) => e.attributes.status)).toEqual(['in_progress', 'ok']);
    expect(got[0]!.attributes.schedule).toEqual({ every_seconds: 60 });
  });

  it('never changes what the job does: disabled SDK, broken SDK, unusable slug', async () => {
    const off = fresh({ enabled: false });
    expect(await monitor('x', '* * * * *', async () => 'ran')).toBe('ran');
    expect(checkIn('x', 'ok')).toBeUndefined();
    expect(off.transport.requests).toHaveLength(0);
    off.client.close();

    const { client, events } = fresh();
    expect(await monitor('***', '* * * * *', async () => 'ran')).toBe('ran');
    expect(await checkIns(events)).toHaveLength(0);
    client.emit = () => {
      throw new Error('sdk bug');
    };
    expect(await monitor('x', '* * * * *', async () => 'ran')).toBe('ran');
    const boom = new Error('real');
    await expect(monitor('x', undefined, async () => Promise.reject(boom))).rejects.toBe(boom);
  });
});

describe('checkIn()', () => {
  it('manual check-ins: returns the id to reuse, normalises the slug, sends a schedule only when given', async () => {
    const { events } = fresh();
    const id = checkIn('Mail: Digest', 'in_progress', { schedule: { everySeconds: 300.4, graceSeconds: 30 } });
    expect(id).toMatch(/^[0-9a-f-]{36}$/);
    expect(checkIn('Mail: Digest', 'ok', { checkInId: id!, durationMs: 1234 })).toBe(id);
    // An id the server would reject is replaced rather than sent.
    expect(checkIn('mail-digest', 'error', { checkInId: 'has spaces' })).not.toBe('has spaces');
    expect(checkIn('mail-digest', 'done' as never)).toBeUndefined();
    const got = await checkIns(events);
    expect(got.map((e) => [e.attributes.monitor, e.attributes.status])).toEqual([
      ['mail-digest', 'in_progress'],
      ['mail-digest', 'ok'],
      ['mail-digest', 'error'],
    ]);
    expect(got[0]!.attributes.schedule).toEqual({ every_seconds: 300, grace_seconds: 30 });
    expect(got[1]).toMatchObject({ duration_ms: 1234, attributes: { check_in_id: id } });
    expect(got[1]!.attributes.schedule).toBeUndefined();
    // Unusable schedules are left out instead of making the server reject the check-in.
    checkIn('mail-digest', 'ok', { schedule: { everySeconds: 0 } });
    checkIn('mail-digest', 'ok', { schedule: '   ' });
    expect((await checkIns(events)).slice(3).map((e) => e.attributes.schedule)).toEqual([undefined, undefined]);
  });

  it('slugs', () => {
    expect(monitorSlug('nightly-report')).toBe('nightly-report');
    expect(monitorSlug('bull:Mail  Digest/v2')).toBe('bull-mail-digest-v2');
    expect(monitorSlug('__cleanup__')).toBe('cleanup__');
    expect(monitorSlug('x'.repeat(300))).toHaveLength(100);
    expect(monitorSlug('***')).toBeUndefined();
    expect(monitorSlug('')).toBeUndefined();
  });
});

describe('BullMQ monitor option', () => {
  const job = (over: Partial<JobLike> = {}): JobLike => ({
    id: 'repeat:9f2c:1794477600000',
    name: 'Digest',
    queueName: 'mail',
    queueQualifiedName: 'bull:mail',
    attemptsMade: 0,
    timestamp: 1794477600000,
    opts: { attempts: 1, repeat: { pattern: '0 3 * * *', tz: 'Europe/Istanbul', count: 7 } },
    ...over,
  });

  it('is opt-in, and then reports repeatable jobs keyed by queue and job name on their own schedule', async () => {
    const { events } = fresh();
    expect(await wrapProcessor(async () => 'sent')(job())).toBe('sent');
    expect(await checkIns(events)).toHaveLength(0);

    const processor = wrapProcessor(async () => 'sent', { monitor: true });
    expect(await processor(job())).toBe('sent');
    // A one-off job on the same worker has no schedule to be late for.
    expect(await processor(job({ id: '18', name: 'send', opts: { attempts: 1 } }))).toBe('sent');
    const got = await checkIns(events);
    expect(got.map((e) => [e.attributes.monitor, e.attributes.status])).toEqual([
      ['mail-digest', 'in_progress'],
      ['mail-digest', 'ok'],
    ]);
    expect(got[0]!.attributes.schedule).toEqual({ cron: '0 3 * * *', timezone: 'Europe/Istanbul' });
    expect(got[1]!.attributes.check_in_id).toBe(got[0]!.attributes.check_in_id);
    // The execution id itself: letters only, so neither scrubber can mistake it for a number.
    expect(got[0]!.attributes.check_in_id).toBe(executionId(job(), 'bull:mail'));
    expect(got[0]!.attributes.check_in_id).toMatch(/^ex1[a-p]{32}$/);
    expect(typeof got[1]!.duration_ms).toBe('number');
    // Job identity rides along as context, as on every event of the attempt.
    expect(got[0]!.attributes).toMatchObject({ queue_namespace: 'bull:mail', job_name: 'Digest', attempt: 1 });
  });

  it('a failed attempt that will be retried is not a failed run; the last attempt is', async () => {
    const { events } = fresh();
    const boom = new Error('smtp down');
    const processor = wrapProcessor(
      async () => {
        throw boom;
      },
      { monitor: { graceSeconds: 90, maxRuntimeSeconds: 600 } },
    );
    const repeat = { every: 300_000 };
    await expect(processor(job({ opts: { attempts: 2, repeat } }))).rejects.toBe(boom);
    let got = await checkIns(events);
    expect(got.map((e) => e.attributes.status)).toEqual(['in_progress']);
    expect(got[0]!.attributes.schedule).toEqual({ every_seconds: 300, grace_seconds: 90, max_runtime_seconds: 600 });

    await expect(processor(job({ attemptsMade: 1, opts: { attempts: 2, repeat } }))).rejects.toBe(boom);
    got = await checkIns(events);
    expect(got.map((e) => e.attributes.status)).toEqual(['in_progress', 'in_progress', 'error']);
    expect(new Set(got.map((e) => e.attributes.check_in_id)).size).toBe(1);

    // BullMQ's UnrecoverableError ends the job whatever attempts remain.
    const fatal = Object.assign(new Error('bad input'), { name: 'UnrecoverableError' });
    await expect(wrapProcessor(async () => Promise.reject(fatal), { monitor: true })(job({ opts: { attempts: 5, repeat } }))).rejects.toBe(fatal);
    expect((await checkIns(events)).map((e) => e.attributes.status).slice(3)).toEqual(['in_progress', 'error']);
    // Failures are still captured by the processor boundary exactly as without monitors
    // (`boom` is one Error instance thrown twice, hence one event; plus `fatal`).
    expect((await events()).filter((e) => e.kind === 'error')).toHaveLength(2);
  });

  it('custom slug and schedule; returning no slug leaves a job unmonitored', async () => {
    const { events } = fresh();
    const processor = wrapProcessor(async () => 1, {
      monitor: {
        slug: (j) => (j.name === 'skip' ? undefined : `billing.${j.name}`),
        schedule: () => ({ cron: '15 * * * *', maxRuntimeSeconds: 30 }),
        maxRuntimeSeconds: 600,
      },
    });
    await processor(job({ name: 'invoice', opts: {} }));
    await processor(job({ name: 'skip', opts: {} }));
    const got = await checkIns(events);
    expect(got.map((e) => e.attributes.monitor)).toEqual(['billing.invoice', 'billing.invoice']);
    // The per-job schedule wins over the option-level default.
    expect(got[0]!.attributes.schedule).toEqual({ cron: '15 * * * *', max_runtime_seconds: 30 });
  });
});
