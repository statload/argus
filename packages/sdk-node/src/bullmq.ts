/**
 * BullMQ integration (`@getargus/node/bullmq`) for the CUSTOMER's queues. Structurally typed:
 * no dependency on bullmq. Job `data` and return values are never read.
 *
 *   const worker = new Worker('mail', wrapProcessor(async (job) => { … }), opts);
 *   instrumentWorker(worker);
 *   await queue.add('send', data, withJobTrace({ attempts: 3 }));   // producer side
 *
 * Repeatable jobs can report to a schedule monitor (opt-in), so a run that did not happen alerts:
 *
 *   wrapProcessor(processor, { monitor: true });   // slug `<queue>-<job name>`, schedule = the job's repeat options
 */
import { createHash } from 'node:crypto';
import { captureException, getClient, globalSingleton, parseTraceparent, track, type CaptureOptions, type Unsubscribe } from '@getargus/core';
import { runWithContext } from './context';
import { checkIn, monitorSlug, type MonitorSchedule, type MonitorTolerances } from './monitor';
import { getTraceparent, startSpan } from './spans';

export interface JobLike {
  id?: string | undefined;
  name?: string;
  queueName?: string;
  /** `bull:<queue>` on real BullMQ jobs. */
  queueQualifiedName?: string;
  attemptsMade?: number;
  attemptsStarted?: number;
  /** Creation time of this job instance (ms). */
  timestamp?: number;
  finishedOn?: number | null;
  /** How often BullMQ found this job stalled (its worker stopped renewing the lock) and re-queued it. */
  stalledCounter?: number;
  opts?: {
    attempts?: number;
    /** Retry delay: milliseconds, or `{ type, delay }`. */
    backoff?: number | { type?: string; delay?: number } | undefined;
    telemetry?: { metadata?: string } | undefined;
    /** Present on instances of a repeatable job / job scheduler. */
    repeat?: { pattern?: string; cron?: string; tz?: string; every?: number; [key: string]: unknown } | undefined;
    [key: string]: unknown;
  };
}

export interface BullmqMonitorOptions extends MonitorTolerances {
  /**
   * Monitor slug of a job; return `undefined` to leave the job unmonitored.
   * Default: `<queue name>-<job name>`, for jobs that carry repeat options only.
   */
  slug?: (job: JobLike) => string | undefined;
  /** Expected schedule of a job. Default: the job's own repeat options (`pattern` + `tz`, or `every`). */
  schedule?: (job: JobLike) => MonitorSchedule | undefined;
}

export interface WorkerLike {
  name?: string;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any -- must accept BullMQ's typed overloads
  on(event: string, listener: (...args: any[]) => void): unknown;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  off?(event: string, listener: (...args: any[]) => void): unknown;
}

export interface BullmqOptions {
  /** Overrides the queue namespace (default: `job.queueQualifiedName` or `bull:<queueName>`). */
  queueNamespace?: string;
  /** Where the producer stored the trace context. Default: `job.opts.telemetry.metadata`. */
  getTraceparent?: (job: JobLike) => string | undefined;
  /**
   * Report each run of a repeatable job as monitor check-ins (`in_progress` → `ok` / `error`),
   * so Argus alerts when a scheduled run is missing, late, failing or stuck. Off by default.
   */
  monitor?: boolean | BullmqMonitorOptions;
}

interface AttemptRecord {
  attempt: number;
  captureId: string | undefined;
}

// execution id → attempt already reported by the processor boundary.
// Shared across bundles; bounded so a worker that never emits `failed` cannot leak.
const attempts = (): Map<string, AttemptRecord> => globalSingleton('bullmq.attempts', () => new Map<string, AttemptRecord>());
const MAX_TRACKED = 2_000;

function namespaceOf(job: JobLike | undefined, opts: BullmqOptions, workerName?: string): string {
  return opts.queueNamespace ?? job?.queueQualifiedName ?? `bull:${job?.queueName ?? workerName ?? 'unknown'}`;
}

/**
 * Identity of ONE execution of a job: `ex1` + 32 letters `a`–`p` (wire-v1 §10.1).
 *
 * A job id can be reused or manually re-run; the creation timestamp distinguishes executions of
 * the same id. Both are hashed together with the queue namespace instead of being written out,
 * for two reasons:
 *  - the id must survive the scrubber, in the SDK and again in the server. The earlier
 *    `<job id>@<timestamp ms>` did not: a 13-digit timestamp passes the card checksum one time
 *    in ten and became `[card]`. Letters only cannot match any digit rule, whatever is added;
 *  - `job_id` and the queue name are chosen by the application (a phone number or an e-mail
 *    address as a de-duplication id is common), so they stay free text and may be redacted.
 *    The execution id is therefore the whole identity by itself and carries nothing of them.
 * Two jobs of one queue with the same id created in the same millisecond would collide; BullMQ
 * does not allow two live jobs with one id.
 */
export function executionId(job: JobLike, ns: string): string {
  const digest = createHash('sha256').update(`${ns}\n${job.id ?? ''}\n${job.timestamp ?? 0}`).digest();
  let out = 'ex1';
  for (let i = 0; i < 16; i++) out += String.fromCharCode(97 + (digest[i]! >> 4), 97 + (digest[i]! & 15));
  return out;
}

function identity(job: JobLike, ns: string, attempt: number): Record<string, unknown> {
  const out: Record<string, unknown> = {
    queue_namespace: ns,
    job_id: job.id,
    job_name: job.name,
    execution_id: executionId(job, ns),
    attempt,
    max_attempts: job.opts?.attempts ?? 1,
  };
  // The retry policy and a stall are part of what an attempt is: "attempt 3 of 5, exponential
  // backoff from 1 s, re-queued once after a stall" (wire-v1 §3). Only when they apply.
  const backoff = job.opts?.backoff;
  const delay = typeof backoff === 'number' ? backoff : backoff?.delay;
  if (typeof delay === 'number' && Number.isFinite(delay) && delay >= 0) out.backoff_delay_ms = delay;
  if (typeof backoff === 'object' && backoff && typeof backoff.type === 'string' && /^[a-z_-]{1,24}$/i.test(backoff.type)) out.backoff_type = backoff.type;
  if (typeof job.stalledCounter === 'number' && job.stalledCounter > 0) out.stalled_count = job.stalledCounter;
  return out;
}

/** The schedule BullMQ itself runs the job on. `every` is milliseconds. */
function repeatSchedule(job: JobLike): MonitorSchedule | undefined {
  const repeat = job.opts?.repeat;
  if (!repeat || typeof repeat !== 'object') return undefined;
  const pattern = typeof repeat.pattern === 'string' ? repeat.pattern : typeof repeat.cron === 'string' ? repeat.cron : undefined;
  if (pattern) return typeof repeat.tz === 'string' && repeat.tz ? { cron: pattern, timezone: repeat.tz } : { cron: pattern };
  if (typeof repeat.every === 'number' && repeat.every >= 1000) return { everySeconds: Math.round(repeat.every / 1000) };
  return undefined;
}

interface MonitorTarget {
  slug: string;
  schedule: MonitorSchedule | undefined;
  checkInId: string;
}

/** Which monitor a job reports to, if any. Jobs without a schedule are not monitored by default. */
function monitorTarget(job: JobLike, options: BullmqOptions): MonitorTarget | undefined {
  if (!options.monitor) return undefined;
  const o: BullmqMonitorOptions = options.monitor === true ? {} : options.monitor;
  let schedule = o.schedule ? o.schedule(job) : repeatSchedule(job);
  const name = o.slug ? o.slug(job) : schedule !== undefined ? `${job.queueName ?? 'queue'}-${job.name ?? 'job'}` : undefined;
  const slug = name === undefined ? undefined : monitorSlug(name);
  if (!slug) return undefined;
  if (schedule !== undefined && (o.graceSeconds !== undefined || o.maxRuntimeSeconds !== undefined)) {
    const base: Exclude<MonitorSchedule, string> = typeof schedule === 'string' ? { cron: schedule } : schedule;
    schedule = {
      ...base,
      ...(base.graceSeconds === undefined && o.graceSeconds !== undefined ? { graceSeconds: o.graceSeconds } : {}),
      ...(base.maxRuntimeSeconds === undefined && o.maxRuntimeSeconds !== undefined ? { maxRuntimeSeconds: o.maxRuntimeSeconds } : {}),
    } as MonitorSchedule;
  }
  // One id for every attempt of the execution: a retry continues the same run.
  return { slug, schedule, checkInId: executionId(job, namespaceOf(job, options)) };
}

function defaultTraceparent(job: JobLike): string | undefined {
  const meta = job.opts?.telemetry?.metadata;
  if (typeof meta !== 'string' || !meta) return undefined;
  if (parseTraceparent(meta)) return meta;
  try {
    const parsed = JSON.parse(meta) as { traceparent?: unknown };
    return typeof parsed.traceparent === 'string' ? parsed.traceparent : undefined;
  } catch {
    return undefined;
  }
}

/** Producer side: carries the current trace context in job metadata so the attempt span can link to it. */
export function withJobTrace<T extends object>(opts?: T): T & { telemetry?: { metadata?: string } } {
  type Out = T & { telemetry?: { metadata?: string } };
  const current = (opts as Out | undefined)?.telemetry;
  const traceparent = getTraceparent();
  if (!traceparent || current?.metadata) return (opts ?? {}) as Out;
  return { ...(opts as T), telemetry: { ...current, metadata: traceparent } };
}

/**
 * Processor boundary. Each attempt runs in its own context and `consumer` span (parented to the
 * producer's trace when present). A failure is captured ONCE here with the real stack and then
 * re-thrown unchanged, so BullMQ's retry/backoff behaviour is exactly as without the wrapper.
 */
// `J` is unconstrained on purpose: the wrapper keeps the processor's own job type (BullMQ's
// `Job<Data>`, or a narrower one the app wrote), so `new Worker(name, wrapProcessor(fn))` type-checks
// exactly like `new Worker(name, fn)`. Internally the job is read through the structural JobLike.
export function wrapProcessor<J, R, Rest extends unknown[]>(
  processor: (job: J, ...rest: Rest) => Promise<R> | R,
  options: BullmqOptions = {},
): (job: J, ...rest: Rest) => Promise<R> {
  return async (typedJob, ...rest) => {
    const job = typedJob as unknown as JobLike;
    if (!getClient()?.enabled) return processor(typedJob, ...rest);
    let ns: string;
    let attempt: number;
    let span: ReturnType<typeof startSpan>;
    let mon: MonitorTarget | undefined;
    try {
      mon = monitorTarget(job, options);
      ns = namespaceOf(job, options);
      // attemptsMade counts finished attempts; the running one is +1.
      attempt = Math.max(job.attemptsStarted ?? 0, (job.attemptsMade ?? 0) + 1);
      span = startSpan(`bullmq.${job.queueName ?? ns}.process`, {
        kind: 'consumer',
        root: true,
        traceparent: (options.getTraceparent ?? defaultTraceparent)(job),
        attributes: identity(job, ns, attempt),
      });
    } catch {
      return processor(typedJob, ...rest);
    }
    return runWithContext({ ...span.context, attributes: identity(job, ns, attempt) }, async () => {
      const started = Date.now();
      if (mon) checkIn(mon.slug, 'in_progress', { checkInId: mon.checkInId, schedule: mon.schedule });
      try {
        const result = await processor(typedJob, ...rest);
        span.end('ok');
        if (mon) checkIn(mon.slug, 'ok', { checkInId: mon.checkInId, schedule: mon.schedule, durationMs: Date.now() - started });
        return result;
      } catch (err) {
        // An attempt that will be retried is not the run's outcome: the run stays in progress
        // until a retry succeeds or the last attempt fails, so one flaky attempt does not alert.
        const final = attempt >= (job.opts?.attempts ?? 1) || (err as { name?: string } | null)?.name === 'UnrecoverableError';
        if (mon && final) checkIn(mon.slug, 'error', { checkInId: mon.checkInId, schedule: mon.schedule, durationMs: Date.now() - started });
        try {
          const maxAttempts = job.opts?.attempts ?? 1;
          const opts: CaptureOptions = {
            mechanism: 'bullmq',
            handled: false,
            name: 'bullmq.job.attempt_failed',
            // Estimate only: custom backoff/unrecoverable errors are reconciled in the `failed` listener.
            attributes: { ...identity(job, ns, attempt), signal: 'attempt_failed', final_attempt_estimate: attempt >= maxAttempts },
          };
          const captureId = captureException(err, opts);
          const map = attempts();
          if (map.size >= MAX_TRACKED) map.delete(map.keys().next().value as string);
          map.set(executionId(job, ns), { attempt, captureId });
          span.end('error');
        } catch {
          /* telemetry must not change the job outcome */
        }
        throw err;
      }
    });
  };
}

/**
 * Worker listeners:
 *  - `failed`: does NOT count the attempt again when the processor boundary already reported it;
 *    emits `bullmq.job.retries_exhausted` (domain event) when the job reached its terminal failed
 *    state. Failures that never went through the wrapper are captured here.
 *  - `error`: infrastructure error of the worker (connection, lock renewal) — not a job failure.
 *  - `stalled`: a signal, recorded as a domain event; no exception is invented for it.
 */
export function instrumentWorker(worker: WorkerLike, options: BullmqOptions = {}): Unsubscribe {
  let lastWorkerError = { message: '', at: 0 };

  const onFailed = (job: JobLike | undefined, err: unknown, _prev?: string): void => {
    try {
      if (!getClient()?.enabled) return;
      const ns = namespaceOf(job, options, worker.name);
      if (!job) {
        captureException(err, { mechanism: 'bullmq', handled: false, name: 'bullmq.job.attempt_failed', attributes: { queue_namespace: ns, signal: 'attempt_failed', job_missing: true } });
        return;
      }
      const key = executionId(job, ns);
      const seen = attempts().get(key);
      attempts().delete(key);
      // After a failure BullMQ has already incremented attemptsMade.
      const attempt = seen?.attempt ?? Math.max(1, job.attemptsMade ?? 1);
      const maxAttempts = job.opts?.attempts ?? 1;
      let captureId = seen?.captureId;
      if (!seen) {
        // Not reported by the processor boundary (unwrapped processor, or a failure outside it
        // such as "job stalled more than allowable limit").
        captureId = captureException(err, {
          mechanism: 'bullmq',
          handled: false,
          name: 'bullmq.job.attempt_failed',
          attributes: { ...identity(job, ns, attempt), signal: 'attempt_failed', final_attempt_estimate: attempt >= maxAttempts },
        });
      }
      // Terminal state: `finishedOn` is only set when the job moved to the failed set. Without it
      // fall back to the attempts estimate and say so — attemptsMade alone does not describe every retry policy.
      const finished = typeof job.finishedOn === 'number';
      const unrecoverable = (err as { name?: string } | null)?.name === 'UnrecoverableError';
      const exhausted = finished || unrecoverable || attempt >= maxAttempts;
      if (exhausted) {
        track(
          'bullmq.job.retries_exhausted',
          { ...identity(job, ns, attempt), capture_id: captureId, final_state_source: finished ? 'finished_on' : unrecoverable ? 'unrecoverable_error' : 'attempts_estimate' },
          { level: 'error', outcome: 'error' },
        );
      }
    } catch {
      /* ignore */
    }
  };

  const onError = (err: unknown): void => {
    try {
      if (!getClient()?.enabled) return;
      // Reconnect loops emit the same error repeatedly: report a given message at most once a minute.
      const message = String((err as { message?: unknown } | null)?.message ?? err);
      const now = Date.now();
      if (message === lastWorkerError.message && now - lastWorkerError.at < 60_000) {
        getClient()?.health.drop('throttled');
        return;
      }
      lastWorkerError = { message, at: now };
      captureException(err, {
        mechanism: 'bullmq',
        handled: true,
        name: 'bullmq.worker.error',
        attributes: { queue_namespace: namespaceOf(undefined, options, worker.name), signal: 'worker_error', infrastructure: true },
      });
    } catch {
      /* ignore */
    }
  };

  const onStalled = (jobId: string, _prev?: string): void => {
    try {
      track('bullmq.job.stalled', { queue_namespace: namespaceOf(undefined, options, worker.name), job_id: jobId, signal: 'stalled' }, { level: 'warning' });
    } catch {
      /* ignore */
    }
  };

  worker.on('failed', onFailed as (...args: unknown[]) => void);
  worker.on('error', onError as (...args: unknown[]) => void);
  worker.on('stalled', onStalled as (...args: unknown[]) => void);
  return () => {
    worker.off?.('failed', onFailed as (...args: unknown[]) => void);
    worker.off?.('error', onError as (...args: unknown[]) => void);
    worker.off?.('stalled', onStalled as (...args: unknown[]) => void);
  };
}
