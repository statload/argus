/**
 * BullMQ integration (`@getargus/node/bullmq`) for the CUSTOMER's queues. Structurally typed:
 * no dependency on bullmq. Job `data` and return values are never read.
 *
 *   import * as bullmq from 'bullmq';
 *   instrumentBullmq(bullmq);   // every worker and producer of the process, once at startup
 *
 * or per worker: `new Worker('mail', wrapProcessor(async (job) => { … }), opts)` + `instrumentWorker(worker)`,
 * and per job on the producer side: `queue.add('send', data, withJobTrace({ attempts: 3 }))`.
 *
 * Repeatable jobs can report to a schedule monitor (opt-in), so a run that did not happen alerts:
 *
 *   wrapProcessor(processor, { monitor: true });   // slug `<queue>-<job name>`, schedule = the job's repeat options
 */
import { createHash } from 'node:crypto';
import { captureException, getClient, globalSingleton, normalizePath, parseTraceparent, track, type CaptureOptions, type Unsubscribe } from '@getargus/core';
import { runWithContext } from './context';
import { patched, sdkOff } from './dependency';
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

// A job id can be reused or manually re-run; the creation timestamp distinguishes executions of
// the same id. Both are hashed together with the queue namespace instead of being written out,
// for two reasons:
//  - the id must survive the scrubber, in the SDK and again in the server. The earlier
//    `<job id>@<timestamp ms>` did not: a 13-digit timestamp passes the card checksum one time
//    in ten and became `[card]`. Letters only cannot match any digit rule, whatever is added;
//  - `job_id` and the queue name are chosen by the application (a phone number or an e-mail
//    address as a de-duplication id is common), so they stay free text and may be redacted.
//    The execution id is therefore the whole identity by itself and carries nothing of them.
// Two jobs of one queue with the same id created in the same millisecond would collide; BullMQ
// does not allow two live jobs with one id.
/** Identity of ONE execution of a job: `ex1` + 32 letters `a`–`p` (wire-v1 §10.1). */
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

// `attributes.route` of an attempt span: `<queue>/<job name>` (the server keys job latency by it,
// docs/adr/0013). Both are the app's text; a part that looks like an id becomes `:id`.
function jobRoute(job: JobLike, ns: string): string {
  const queue = typeof job.queueName === 'string' && job.queueName ? job.queueName : ns;
  const name = typeof job.name === 'string' && job.name ? `/${job.name}` : '';
  return normalizePath(`${queue}${name}`.slice(0, 200));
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

/** Producer side: carries the current trace context in job metadata so the attempt span can link to it. `instrumentBullmq` does this for every job. */
export function withJobTrace<T extends object>(opts?: T): T & { telemetry?: { metadata?: string } } {
  type Out = T & { telemetry?: { metadata?: string } };
  const current = (opts as Out | undefined)?.telemetry;
  const traceparent = getTraceparent();
  if (!traceparent || current?.metadata) return (opts ?? {}) as Out;
  return { ...(opts as T), telemetry: { ...current, metadata: traceparent } };
}

// `DelayedError` (after `job.moveToDelayed`), `WaitingError` / `WaitingChildrenError` (after
// `moveToWaitingChildren`) and the manual rate limit (`Worker.RateLimitError()`). BullMQ moves
// the job and emits no `failed` for them; reporting them would count a failure that never was.
/** Errors a processor throws to steer BullMQ, not because the attempt failed. */
export function isControlFlowError(err: unknown): boolean {
  try {
    const e = err as { name?: unknown; message?: unknown } | null;
    if (!e || typeof e !== 'object') return false;
    return e.name === 'DelayedError' || e.name === 'WaitingError' || e.name === 'WaitingChildrenError' || e.message === 'bullmq:rateLimitExceeded';
  } catch {
    return false;
  }
}

// Marks a processor returned by `wrapProcessor`, so the prototype patch of `instrumentBullmq`
// does not open a second attempt span around it.
const WRAPPED = Symbol.for('argus.bullmq.wrapped');

/**
 * One attempt of a job: its own context and `consumer` span (parented to the producer's trace
 * when present). A failure is captured ONCE with the real stack and re-thrown unchanged, so
 * BullMQ's retry / backoff behaviour is exactly as without Argus.
 */
async function runAttempt<R>(job: JobLike, options: BullmqOptions, call: () => Promise<R> | R): Promise<R> {
  if (!getClient()?.enabled) return call();
  let ns: string;
  let attempt: number;
  let span: ReturnType<typeof startSpan>;
  let mon: MonitorTarget | undefined;
  // Once per attempt for the span and the context (the execution id in it is a SHA-256); each
  // gets its own copy. A failure's capture reads the job again, as it is when it failed.
  let ids: Record<string, unknown>;
  try {
    mon = monitorTarget(job, options);
    ns = namespaceOf(job, options);
    // attemptsMade counts finished attempts; the running one is +1.
    attempt = Math.max(job.attemptsStarted ?? 0, (job.attemptsMade ?? 0) + 1);
    ids = identity(job, ns, attempt);
    span = startSpan(`bullmq.${job.queueName ?? ns}.process`, {
      kind: 'consumer',
      root: true,
      traceparent: (options.getTraceparent ?? defaultTraceparent)(job),
      attributes: { ...ids, route: jobRoute(job, ns) },
    });
  } catch {
    return call();
  }
  return runWithContext({ ...span.context, attributes: { ...ids } }, async () => {
    const started = Date.now();
    if (mon) checkIn(mon.slug, 'in_progress', { checkInId: mon.checkInId, schedule: mon.schedule });
    try {
      const result = await call();
      span.end('ok');
      if (mon) checkIn(mon.slug, 'ok', { checkInId: mon.checkInId, schedule: mon.schedule, durationMs: Date.now() - started });
      return result;
    } catch (err) {
      if (isControlFlowError(err)) {
        // Not an outcome: the job continues later (delayed, waiting for children, rate limited).
        span.end('ok');
        throw err;
      }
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
        map.set(ids.execution_id as string, { attempt, captureId });
        span.end('error');
      } catch {
        /* telemetry must not change the job outcome */
      }
      throw err;
    }
  });
}

/**
 * Processor boundary for one worker (see `instrumentBullmq` for all workers at once).
 */
// `J` is unconstrained on purpose: the wrapper keeps the processor's own job type (BullMQ's
// `Job<Data>`, or a narrower one the app wrote), so `new Worker(name, wrapProcessor(fn))` type-checks
// exactly like `new Worker(name, fn)`. Internally the job is read through the structural JobLike.
export function wrapProcessor<J, R, Rest extends unknown[]>(
  processor: (job: J, ...rest: Rest) => Promise<R> | R,
  options: BullmqOptions = {},
): (job: J, ...rest: Rest) => Promise<R> {
  const wrapped = (typedJob: J, ...rest: Rest): Promise<R> => runAttempt(typedJob as unknown as JobLike, options, () => processor(typedJob, ...rest));
  Object.defineProperty(wrapped, WRAPPED, { value: true });
  return wrapped;
}

type Listener = (...args: unknown[]) => void;

interface Observer {
  failed: (job: JobLike | undefined, err: unknown) => void;
  error: (err: unknown) => void;
  stalled: (jobId: string) => void;
}

/**
 * What the worker events mean:
 *  - `failed`: does NOT count the attempt again when the processor boundary already reported it;
 *    emits `bullmq.job.retries_exhausted` (domain event) when the job reached its terminal failed
 *    state. Failures that never went through the boundary are captured here.
 *  - `error`: infrastructure error of the worker (connection, lock renewal) — not a job failure.
 *  - `stalled`: a signal, recorded as a domain event; no exception is invented for it.
 */
function observer(options: BullmqOptions, workerName: () => string | undefined): Observer {
  let lastWorkerError = { message: '', at: 0 };
  return {
    failed(job, err) {
      try {
        if (!getClient()?.enabled || isControlFlowError(err)) return;
        const ns = namespaceOf(job, options, workerName());
        if (!job) {
          captureException(err, { mechanism: 'bullmq', handled: false, name: 'bullmq.job.attempt_failed', attributes: { queue_namespace: ns, signal: 'attempt_failed', job_missing: true } });
          return;
        }
        const key = executionId(job, ns);
        const seen = attempts().get(key);
        attempts().delete(key);
        // After a failure BullMQ has already incremented attemptsMade. A failure BullMQ decides
        // before the processor runs (a job that stalled too often) follows a start that made no attempt.
        const attempt = seen?.attempt ?? Math.max(1, job.attemptsMade ?? 1, job.attemptsStarted ?? 0);
        const maxAttempts = job.opts?.attempts ?? 1;
        let captureId = seen?.captureId;
        if (!seen) {
          // Not reported by the processor boundary (no boundary, or a failure outside it).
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
        if (finished || unrecoverable || attempt >= maxAttempts) {
          track(
            'bullmq.job.retries_exhausted',
            { ...identity(job, ns, attempt), capture_id: captureId, final_state_source: finished ? 'finished_on' : unrecoverable ? 'unrecoverable_error' : 'attempts_estimate' },
            { level: 'error', outcome: 'error' },
          );
        }
      } catch {
        /* ignore */
      }
    },
    error(err) {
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
          attributes: { queue_namespace: namespaceOf(undefined, options, workerName()), signal: 'worker_error', infrastructure: true },
        });
      } catch {
        /* ignore */
      }
    },
    stalled(jobId) {
      try {
        track('bullmq.job.stalled', { queue_namespace: namespaceOf(undefined, options, workerName()), job_id: jobId, signal: 'stalled' }, { level: 'warning' });
      } catch {
        /* ignore */
      }
    },
  };
}

function observe(o: Observer, event: unknown, args: unknown[]): void {
  if (event === 'failed') o.failed(args[0] as JobLike | undefined, args[1]);
  else if (event === 'error') o.error(args[0]);
  else if (event === 'stalled') o.stalled(args[0] as string);
}

// Workers already observed (by `instrumentWorker` or the prototype patch): never twice.
const observed = (): WeakSet<object> => globalSingleton('bullmq.observed', () => new WeakSet<object>());
const PATCH = Symbol.for('argus.bullmq.patch');

// Observes `emit` itself instead of adding listeners: an `error` listener would change the
// worker's behaviour — without one, BullMQ prints every worker error to stderr (its `emit` falls
// back to `console.error`); with one, that output would disappear.
/** Reports one worker's events, without adding a listener. */
export function instrumentWorker(worker: WorkerLike, options: BullmqOptions = {}): Unsubscribe {
  if (sdkOff()) return () => {};
  const w = worker as WorkerLike & { emit?: (event: string | symbol, ...args: unknown[]) => boolean; [PATCH]?: boolean };
  if (observed().has(w) || isPatched(w)) return () => {};
  observed().add(w);
  const o = observer(options, () => w.name);
  if (typeof w.emit === 'function') {
    const original = w.emit;
    const own = Object.prototype.hasOwnProperty.call(w, 'emit');
    const emit = function (this: unknown, event: string | symbol, ...args: unknown[]): boolean {
      observe(o, event, args);
      return original.call(this, event, ...args);
    };
    w.emit = emit;
    return () => {
      if (w.emit === emit) restore(w as unknown as Record<string, unknown>, 'emit', original, own);
      observed().delete(w);
    };
  }
  // No `emit` to observe: listen to the events that carry no behaviour of their own. `error` is
  // left alone (a listener would change it, see above).
  const onFailed: Listener = (job, err) => o.failed(job as JobLike | undefined, err);
  const onStalled: Listener = (jobId) => o.stalled(jobId as string);
  w.on('failed', onFailed);
  w.on('stalled', onStalled);
  return () => {
    w.off?.('failed', onFailed);
    w.off?.('stalled', onStalled);
    observed().delete(w);
  };
}

/** The classes of the application's own `bullmq` import. */
export interface BullmqModuleLike {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any -- any class
  Worker: abstract new (...args: any[]) => any;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  Queue?: abstract new (...args: any[]) => any;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  FlowProducer?: abstract new (...args: any[]) => any;
}

type JobOpts = { telemetry?: { metadata?: string; omitContext?: boolean }; repeat?: unknown } | undefined;
type JobNode = { opts?: JobOpts; children?: unknown };
type Producer = { opts?: { telemetry?: unknown }; telemetry?: unknown; jobsOpts?: JobOpts };
type Change = [key: string, index: number, change: (tp: string, arg: unknown, self: Producer) => unknown];

/**
 * What `withJobTrace` adds, for the producer patch: a copy of `opts` with the trace, or `opts`
 * itself when the job carries a trace already (`withJobTrace`), asks for none (`omitContext`) or
 * repeats (its runs are not caused by this request). `defaults`: the queue's job defaults, which
 * BullMQ's `add` merges shallowly; their `telemetry` is kept the same way.
 */
function traced(opts: JobOpts, tp: string, defaults?: JobOpts): JobOpts {
  if (opts !== undefined && (typeof opts !== 'object' || opts === null)) return opts;
  const base = opts && 'telemetry' in opts ? opts.telemetry : defaults?.telemetry;
  if (opts?.repeat || base?.metadata || base?.omitContext) return opts;
  return { ...opts, telemetry: { ...base, metadata: tp } };
}

/** A copy of an `addBulk` entry or a flow (its children too), with `traced` options. */
function node(n: unknown, tp: string): unknown {
  if (!n || typeof n !== 'object') return n;
  const src = n as JobNode;
  const out: JobNode = { ...src, opts: traced(src.opts, tp) };
  if (Array.isArray(src.children)) out.children = src.children.map((c) => node(c, tp));
  return out;
}

const nodes = (tp: string, list: unknown): unknown => (Array.isArray(list) ? list.map((n) => node(n, tp)) : list);

/**
 * Producer side of `instrumentBullmq`: argument `index` of each method becomes `change`'s copy.
 * Without an enabled client or an active span, or with BullMQ's own telemetry configured (it owns
 * the job metadata then), the method gets the caller's arguments as they are.
 */
function patchProducer(cls: unknown, methods: Change[]): () => void {
  const proto = (cls as { prototype?: Record<string, unknown> } | undefined)?.prototype;
  const undo: (() => void)[] = [];
  for (const [key, index, change] of proto ? methods : []) {
    const original = proto![key];
    if (typeof original !== 'function') continue;
    const own = Object.prototype.hasOwnProperty.call(proto, key);
    const patched = function (this: Producer, ...args: unknown[]): unknown {
      try {
        const tp = getClient()?.enabled && !this.opts?.telemetry && !this.telemetry ? getTraceparent() : undefined;
        if (tp) args[index] = change(tp, args[index], this);
      } catch {
        /* the caller's arguments as they are */
      }
      return original.apply(this, args);
    };
    proto![key] = patched;
    undo.push(() => proto![key] === patched && restore(proto!, key, original, own));
  }
  return () => undo.forEach((u) => u());
}

interface WorkerProto {
  emit: (this: object, event: string | symbol, ...args: unknown[]) => boolean;
  callProcessJob?: (this: { processFn?: unknown }, job: JobLike, token?: string, signal?: unknown) => unknown;
  [PATCH]?: boolean;
}

/** Puts a patched method back the way it was: an inherited one by removing the own property. */
function restore(target: Record<string, unknown>, key: string, original: unknown, own: boolean): void {
  if (own) target[key] = original;
  else delete target[key];
}

function isPatched(w: object): boolean {
  try {
    // Through the prototype chain: a subclass of the patched Worker is patched too.
    return (w as WorkerProto)[PATCH] === true;
  } catch {
    return false;
  }
}

// Patches the classes the application itself imports. Worker: `emit` (observed as
// `instrumentWorker` does) and the processor boundary `callProcessJob` (each attempt a span, a
// failure captured with its real stack, then re-thrown unchanged). Nothing about retries, backoff,
// locks or listeners changes. If this BullMQ version has no `callProcessJob`, only the events are
// reported and the capability `bullmq_processor_boundary` says so; `wrapProcessor` then gives the
// span. Producers: `Queue.add` / `addBulk` and `FlowProducer.add` / `addBulk` pass a copy of the
// options with what `withJobTrace` adds (see `traced`; the caller's objects are not changed).
/**
 * Every worker and producer of the process, in one line at startup — created before and after the
 * call, through any factory, sandboxed processors included. A job queued inside a request is
 * linked to it. Returns a function that removes the patches.
 *
 *   import * as bullmq from 'bullmq';
 *   instrumentBullmq(bullmq);
 */
export function instrumentBullmq(mod: BullmqModuleLike, options: BullmqOptions = {}): Unsubscribe {
  // `init` ran and the SDK is off: nothing would be recorded, so nothing is patched.
  if (sdkOff()) return () => {};
  let proto: WorkerProto;
  try {
    proto = (mod.Worker as unknown as { prototype: WorkerProto }).prototype;
    if (!proto || typeof proto.emit !== 'function') return () => {};
    if (proto[PATCH]) return () => {};
  } catch {
    return () => {};
  }
  const observers = new WeakMap<object, Observer>();
  const originalEmit = proto.emit;
  const ownEmit = Object.prototype.hasOwnProperty.call(proto, 'emit');
  const emit = function (this: object, event: string | symbol, ...args: unknown[]): boolean {
    if (event === 'failed' || event === 'error' || event === 'stalled') {
      try {
        // A worker observed by `instrumentWorker` before this call keeps its own observation.
        if (!observed().has(this)) {
          let o = observers.get(this);
          if (!o) {
            o = observer(options, () => (this as { name?: string }).name);
            observers.set(this, o);
          }
          observe(o, event, args);
        }
      } catch {
        /* ignore */
      }
    }
    return originalEmit.call(this, event, ...args);
  };
  const originalCall = typeof proto.callProcessJob === 'function' ? proto.callProcessJob : undefined;
  const callProcessJob = function (this: { processFn?: unknown }, job: JobLike, token?: string, signal?: unknown): unknown {
    // A processor already wrapped with `wrapProcessor` has its own boundary.
    if ((this.processFn as { [WRAPPED]?: boolean } | undefined)?.[WRAPPED]) return originalCall!.call(this, job, token, signal);
    return runAttempt(job, options, () => originalCall!.call(this, job, token, signal));
  };
  proto.emit = emit;
  if (originalCall) proto.callProcessJob = callProcessJob;
  Object.defineProperty(proto, PATCH, { value: true, configurable: true });
  getClient()?.setCapability('bullmq_processor_boundary', originalCall !== undefined);
  const producers = [
    patchProducer(mod.Queue, [
      // `add(name, data, opts)`: the queue's `defaultJobOptions` are `jobsOpts` (BullMQ 5 and 6).
      ['add', 2, (tp, opts, queue) => traced(opts as JobOpts, tp, queue.jobsOpts)],
      ['addBulk', 0, nodes],
    ]),
    patchProducer(mod.FlowProducer, [
      ['add', 0, (tp, flow) => node(flow, tp)],
      ['addBulk', 0, nodes],
    ]),
  ];
  const undo = (): void => {
    producers.splice(0).forEach((u) => u());
    if (proto.emit === emit) restore(proto as unknown as Record<string, unknown>, 'emit', originalEmit, ownEmit);
    if (originalCall && proto.callProcessJob === callProcessJob) proto.callProcessJob = originalCall;
    try {
      delete proto[PATCH];
    } catch {
      /* ignore */
    }
  };
  patched(undo);
  return undo;
}
