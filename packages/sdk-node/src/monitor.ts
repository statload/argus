/**
 * Scheduled-job monitoring ("cron monitors"): tell Argus when a job that should run on a
 * schedule started and how it ended, so the server can alert when it did not run, ran late,
 * failed or ran too long.
 *
 *   await monitor('nightly-report', { cron: '0 3 * * *', timezone: 'Europe/Istanbul' }, () => buildReport());
 *
 * A check-in is an ordinary event (`health` / `argus.monitor.checkin`, wire-v1 §11): no extra
 * endpoint, same spool and retries. It is a `health` event so that `sampleRate` can never drop
 * it — a sampled-out check-in would be reported as a missed run.
 */
import { randomUUID } from 'node:crypto';
import { emit, getClient } from '@argus-sdk/core';

export const CHECKIN_EVENT_NAME = 'argus.monitor.checkin';

export type CheckInStatus = 'in_progress' | 'ok' | 'error';

export interface MonitorTolerances {
  /** How late a run may check in before it counts as missed. Server default: 60. */
  graceSeconds?: number;
  /** How long a run may stay `in_progress` before it counts as timed out. Server default: 1800. */
  maxRuntimeSeconds?: number;
}

/**
 * When the job is expected to run. A string is a cron expression in UTC. Sending a schedule
 * creates the monitor on the first check-in and updates it when the schedule changes.
 */
export type MonitorSchedule =
  | string
  | ({ cron: string; /** IANA zone, e.g. `Europe/Istanbul`. Default UTC. */ timezone?: string } & MonitorTolerances)
  | ({ everySeconds: number } & MonitorTolerances);

export interface CheckInOptions {
  /** Pairs the `in_progress` and the final check-in of one run. Generated when omitted. */
  checkInId?: string;
  durationMs?: number;
  schedule?: MonitorSchedule | undefined;
}

const SLUG = /^[a-z0-9][a-z0-9._-]{0,99}$/;

/** Makes a monitor slug out of a free-form name (`Mail: Digest` → `mail-digest`). */
export function monitorSlug(name: string): string | undefined {
  if (typeof name !== 'string') return undefined;
  const slug = name
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^[^a-z0-9]+/, '')
    .replace(/-+$/, '')
    .slice(0, 100);
  return SLUG.test(slug) ? slug : undefined;
}

const wholeSeconds = (n: unknown, min: number): number | undefined =>
  typeof n === 'number' && Number.isFinite(n) && Math.round(n) >= min ? Math.round(n) : undefined;

/** Wire form of a schedule; `undefined` when it is unusable (the check-in is then sent without one). */
function wireSchedule(schedule: MonitorSchedule | undefined): Record<string, unknown> | undefined {
  if (schedule == null) return undefined;
  const s: Exclude<MonitorSchedule, string> = typeof schedule === 'string' ? { cron: schedule } : schedule;
  const out: Record<string, unknown> = {};
  if ('cron' in s) {
    if (typeof s.cron !== 'string' || !s.cron.trim()) return undefined;
    out.cron = s.cron.trim();
    if (typeof s.timezone === 'string' && s.timezone) out.timezone = s.timezone;
  } else {
    const every = wholeSeconds((s as { everySeconds?: unknown }).everySeconds, 1);
    if (every === undefined) return undefined;
    out.every_seconds = every;
  }
  const grace = wholeSeconds(s.graceSeconds, 0);
  if (grace !== undefined) out.grace_seconds = grace;
  const maxRuntime = wholeSeconds(s.maxRuntimeSeconds, 1);
  if (maxRuntime !== undefined) out.max_runtime_seconds = maxRuntime;
  return out;
}

const CHECK_IN_ID = /^[A-Za-z0-9_-]{1,64}$/;

/**
 * Reports one check-in. Returns the check-in id to pass to the final check-in of the same run,
 * or `undefined` when nothing was sent (SDK disabled, unusable slug). Never throws.
 *
 * In a short-lived process (a cron script), `await flush()` before exiting.
 */
export function checkIn(slug: string, status: CheckInStatus, opts: CheckInOptions = {}): string | undefined {
  try {
    if (!getClient()?.enabled) return undefined;
    const monitorName = monitorSlug(slug);
    if (!monitorName || (status !== 'in_progress' && status !== 'ok' && status !== 'error')) return undefined;
    const checkInId = opts.checkInId && CHECK_IN_ID.test(opts.checkInId) ? opts.checkInId : randomUUID();
    const attributes: Record<string, unknown> = { monitor: monitorName, status, check_in_id: checkInId };
    const schedule = wireSchedule(opts.schedule);
    if (schedule) attributes.schedule = schedule;
    const sent = emit({
      kind: 'health',
      name: CHECKIN_EVENT_NAME,
      level: status === 'error' ? 'error' : 'info',
      attributes,
      ...(status === 'in_progress' ? {} : { outcome: status }),
      ...(typeof opts.durationMs === 'number' ? { duration_ms: opts.durationMs } : {}),
    });
    return sent ? checkInId : undefined;
  } catch {
    // Telemetry must never change what the job does.
    return undefined;
  }
}

/**
 * Runs `fn` as one run of the monitor: `in_progress` before, `ok` or `error` (with the duration)
 * after. The result is returned and an error is re-thrown unchanged; this wrapper does not
 * capture the exception itself.
 */
export async function monitor<T>(slug: string, schedule: MonitorSchedule | undefined, fn: () => T | Promise<T>): Promise<T> {
  const started = Date.now();
  const checkInId = checkIn(slug, 'in_progress', { schedule });
  // Without an id nothing was sent for the start; the final check-in still stands on its own.
  const finish = (status: 'ok' | 'error'): void => {
    checkIn(slug, status, { ...(checkInId ? { checkInId } : {}), durationMs: Date.now() - started, schedule });
  };
  try {
    const result = await fn();
    finish('ok');
    return result;
  } catch (err) {
    finish('error');
    throw err;
  }
}
