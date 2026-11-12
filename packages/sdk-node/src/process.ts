import fs from 'node:fs';
import path from 'node:path';
import { fitEvent, type ArgusClient, type ArgusEvent, type Unsubscribe } from '@argus-sdk/core';
import { getContext, getErrorContext, runWithContext } from './context';

export interface ProcessCaptureOptions {
  /** Directory for synchronous emergency records. `false` → stderr fallback only. */
  emergencyDir: string | false;
  /**
   * `monitor` (default): observe only. Fatal rejections are seen through
   * `uncaughtExceptionMonitor` (origin `unhandledRejection`); termination semantics are untouched.
   * `track`: EXPLICIT policy — installs an `unhandledRejection` listener to record non-fatal
   * rejections. Like any such listener this stops Node from terminating on unhandled
   * rejections (unless `--unhandled-rejections=strict`); choose it only if that is your policy.
   */
  unhandledRejections?: 'monitor' | 'track';
}

const EMERGENCY_MAX_BYTES = 16 * 1024;
const EMERGENCY_MAX_FILES = 100;
const EMERGENCY_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
export const EMERGENCY_STDERR_PREFIX = 'argus-emergency ';

export function unhandledRejectionsMode(): string {
  const args = [...process.execArgv, ...(process.env.NODE_OPTIONS ?? '').split(/\s+/)];
  for (let i = args.length - 1; i >= 0; i--) {
    const m = /^--unhandled-rejections=(\S+)$/.exec(args[i]!);
    if (m) return m[1]!;
  }
  return 'throw';
}

export function sourceMapsEnabled(): boolean {
  if (process.execArgv.includes('--enable-source-maps')) return true;
  if (/(^|\s)--enable-source-maps(\s|$)/.test(process.env.NODE_OPTIONS ?? '')) return true;
  return (process as { sourceMapsEnabled?: boolean }).sourceMapsEnabled === true;
}

/** Bounded, synchronous serialisation for the fatal path: no raw stack, capped frames. */
function emergencyJson(event: ArgusEvent): string {
  const fitted = fitEvent(event, EMERGENCY_MAX_BYTES);
  if (fitted) return JSON.stringify(fitted.event);
  const v = event.exception?.values[0];
  const minimal: ArgusEvent = {
    ...event,
    attributes: { argus_truncated: true },
    exception: { ...event.exception, values: [{ type: v?.type ?? 'Error', message: (v?.message ?? '').slice(0, 512) }] },
  };
  return JSON.stringify(minimal);
}

/**
 * Process-level capture following the Node fatal policy:
 *  - `uncaughtExceptionMonitor` only — no `uncaughtException` listener, exit code and default
 *    stderr output are unchanged, nothing asynchronous is awaited on the fatal path;
 *  - a small synchronous emergency record is written and drained on the next start;
 *    if the disk write fails the already-scrubbed record goes to stderr instead.
 */
export function installProcessCapture(client: ArgusClient, opts: ProcessCaptureOptions): Unsubscribe {
  const dir = opts.emergencyDir;
  let dirReady = false;
  if (dir) {
    try {
      // Prepared during normal operation so the fatal path does a single write.
      fs.mkdirSync(dir, { recursive: true });
      dirReady = true;
    } catch {
      dirReady = false;
    }
  }
  client.setCapability('emergency_record', dirReady ? 'disk' : 'stderr');
  let written = 0;

  const onMonitor = (err: unknown, origin: string): void => {
    try {
      const rejection = origin === 'unhandledRejection';
      // An application `uncaughtException` handler keeps the process alive: not fatal for us.
      const survives = process.listenerCount('uncaughtException') > 0;
      const ctx = getContext() ?? getErrorContext(err) ?? {};
      const { event } = runWithContext(ctx, () => client.prepareException(err, {
        mechanism: rejection ? 'node_rejection' : 'node_uncaught',
        handled: false,
        fatal: !survives,
        attributes: { origin },
        // If another path already reported this Error, a fatal record is still written: the
        // earlier report may only exist in memory. Both carry the same capture id.
        force: !survives,
      }));
      if (!event) return;
      if (survives) {
        client.ingestPrepared(event);
        return;
      }
      const json = emergencyJson(event);
      if (dirReady && dir && written < EMERGENCY_MAX_FILES) {
        try {
          fs.writeFileSync(path.join(dir, `${event.event_id}.json`), json, { flag: 'wx' });
          written++;
          return;
        } catch {
          /* fall through to stderr */
        }
      }
      fs.writeSync(2, `${EMERGENCY_STDERR_PREFIX}${json}\n`);
    } catch {
      /* never interfere with the crash itself */
    }
  };
  process.on('uncaughtExceptionMonitor', onMonitor);
  client.setCapability('uncaught_exception', true);

  const tracking = opts.unhandledRejections === 'track';
  const promises = new WeakMap<object, string>();
  const onRejection = (reason: unknown, promise: Promise<unknown>): void => {
    try {
      const id = client.captureException(reason, { mechanism: 'node_rejection', handled: false, fatal: false });
      if (id && promise) promises.set(promise, id);
    } catch {
      /* ignore */
    }
  };
  const onRejectionHandled = (promise: Promise<unknown>): void => {
    try {
      client.emit({ kind: 'domain', name: 'argus.rejection_handled', level: 'info', attributes: { capture_id: promises.get(promise) ?? null } });
    } catch {
      /* ignore */
    }
  };
  if (tracking) {
    process.on('unhandledRejection', onRejection);
    process.on('rejectionHandled', onRejectionHandled);
  }

  // Capability health: say what is and is not covered instead of claiming all rejections.
  const refresh = (): void => {
    const mode = unhandledRejectionsMode();
    const others = process.listeners('unhandledRejection').filter((l) => l !== onRejection).length;
    let coverage: string;
    if (tracking) coverage = 'tracked_nonfatal';
    else if (mode === 'strict') coverage = 'fatal_via_monitor';
    else if (mode === 'throw' && others === 0) coverage = 'fatal_via_monitor';
    // warn/none/warn-with-error-code, or an application listener: rejections stay non-fatal and unseen.
    else coverage = 'not_covered';
    client.setCapability('unhandled_rejection', coverage);
    client.setCapability('unhandled_rejections_mode', mode);
  };
  const onNewListener = (name: string | symbol): void => {
    if (name === 'unhandledRejection') setImmediate(refresh).unref();
  };
  refresh();
  process.on('newListener', onNewListener);
  process.on('removeListener', onNewListener);

  return () => {
    process.off('uncaughtExceptionMonitor', onMonitor);
    process.off('unhandledRejection', onRejection);
    process.off('rejectionHandled', onRejectionHandled);
    process.off('newListener', onNewListener);
    process.off('removeListener', onNewListener);
  };
}

/**
 * Feeds emergency records of previous runs into the normal delivery path. Files are removed
 * once the events are in a durable spool, or after a delivery attempt when the spool is memory.
 * Returns the number of records drained.
 */
export async function drainEmergencyRecords(client: ArgusClient, dir: string, opts: { durable: boolean; flushTimeoutMs?: number }): Promise<number> {
  let names: string[];
  try {
    names = fs.readdirSync(dir).filter((n) => n.endsWith('.json')).slice(0, EMERGENCY_MAX_FILES);
  } catch {
    return 0;
  }
  const drained: string[] = [];
  for (const name of names) {
    const file = path.join(dir, name);
    try {
      const stat = fs.statSync(file);
      if (stat.size > 4 * EMERGENCY_MAX_BYTES || Date.now() - stat.mtimeMs > EMERGENCY_MAX_AGE_MS) {
        fs.rmSync(file, { force: true });
        client.health.drop(stat.size > 4 * EMERGENCY_MAX_BYTES ? 'too_large' : 'ttl_expired');
        continue;
      }
      const event = JSON.parse(fs.readFileSync(file, 'utf8')) as ArgusEvent;
      if (!event || typeof event.event_id !== 'string' || event.kind !== 'error') throw new Error('invalid');
      // Same event_id as written at crash time: draining twice is deduplicated by the server.
      client.ingestPrepared(event);
      drained.push(file);
    } catch {
      try {
        fs.rmSync(file, { force: true });
      } catch {
        /* ignore */
      }
      client.health.drop('emergency_corrupt');
    }
  }
  if (drained.length === 0) return 0;
  await client.settled();
  if (!opts.durable) await client.flush({ timeoutMs: opts.flushTimeoutMs ?? 5_000 });
  for (const file of drained) {
    try {
      fs.rmSync(file, { force: true });
    } catch {
      /* ignore */
    }
  }
  return drained.length;
}
