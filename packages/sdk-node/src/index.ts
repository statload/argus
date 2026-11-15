/**
 * @getargus/node — process capture, AsyncLocalStorage context, durable file spool, scheduled-job
 * monitors and server-side integrations (subpaths: /next, /trpc, /bullmq).
 */
import { randomUUID } from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import zlib from 'node:zlib';
import {
  FallbackSpool,
  MemorySpool,
  getClient,
  hashToUnit,
  init as coreInit,
  type ArgusClient,
  type ArgusOptions,
  type Unsubscribe,
} from '@getargus/core';
import { getContext } from './context';
import { settlePatches } from './dependency';
import { installDriverMessageRewriter } from './driver-errors';
import { installValidationMessageRewriter } from './validation-errors';
import { FileSpool } from './file-spool';
import { drainEmergencyRecords, installProcessCapture, sourceMapsEnabled } from './process';

export const SDK_NAME = 'argus-node';
export const SDK_VERSION = '0.8.1';

export interface NodeOptions extends ArgusOptions {
  /**
   * Directory for the durable JSONL spool (self-hosted workers with a persistent mount).
   * Omit on serverless / ephemeral disks: a memory spool is used and you should
   * `await flush(timeoutMs)` at the end of the invocation.
   */
  spoolDir?: string;
  /**
   * Where the synchronous fatal record is written. Default: `<spoolDir>/emergency`, or a
   * per-key directory under the OS temp dir. `false` → scrubbed stderr line only.
   */
  emergencyDir?: string | false;
  /** Install `uncaughtExceptionMonitor`. Default true. */
  captureProcessErrors?: boolean;
  /** See `ProcessCaptureOptions.unhandledRejections`. Default `monitor`. */
  unhandledRejections?: 'monitor' | 'track';
}

const gzipAsync = promisify(zlib.gzip);

/** Initialises the Node SDK. Never throws; a misconfiguration yields a disabled client. */
/**
 * Fills what the caller left out from the environment: `ARGUS_DSN`, `ARGUS_ENVIRONMENT`
 * (else `NODE_ENV`) and `ARGUS_RELEASE`. Explicit options always win.
 */
export function withEnvDefaults(options: NodeOptions, env: Record<string, string | undefined> = process.env): NodeOptions {
  const out: NodeOptions = { ...options };
  if (!out.dsn && !out.endpoint && !out.transport && env.ARGUS_DSN) out.dsn = env.ARGUS_DSN;
  if (out.environment === undefined) {
    const environment = env.ARGUS_ENVIRONMENT || env.NODE_ENV;
    if (environment) out.environment = environment;
  }
  if (out.release === undefined && env.ARGUS_RELEASE) out.release = env.ARGUS_RELEASE;
  return out;
}

export function init(input: NodeOptions = {}): ArgusClient {
  const options = withEnvDefaults(input);
  let client: ArgusClient;
  let durable = false;
  let degraded = false;
  try {
    const opts: ArgusOptions = {
      platform: 'node',
      sdk: { name: SDK_NAME, version: SDK_VERSION },
      sessions: false,
      // Many requests share the process: an error takes only its own trace's breadcrumbs.
      ringScope: 'trace',
      processRunId: randomUUID(),
      device: { os: process.platform, os_version: os.release(), arch: process.arch },
      contextProvider: getContext,
      gzip: async (body) => new Uint8Array(await gzipAsync(body)),
      ...options,
      stack: { premapped: sourceMapsEnabled(), ...options.stack },
    };
    if (!opts.spool) {
      if (options.spoolDir) {
        durable = true;
        const dir = path.join(options.spoolDir, 'events');
        // The directory is created by the first spool operation of an active client, not here.
        opts.spool = new FallbackSpool(() => FileSpool.open(dir), {
          onDegrade: () => {
            degraded = true;
            getClient()?.setCapability('durable_spool', false);
          },
          discard: () => fs.rm(dir, { recursive: true, force: true }).catch(() => undefined),
        });
      } else {
        opts.spool = new MemorySpool();
      }
    }
    client = coreInit(opts);
  } catch {
    settlePatches(false);
    return coreInit({ enabled: false });
  }
  // Patches `instrumentHttp` & co. made before init record nothing for a disabled SDK: removed.
  settlePatches(client.enabled);
  if (!client.enabled) return client;
  // Drizzle / PostgreSQL error messages that quote statements, parameters or input values, and
  // validation errors (Zod) that quote what was submitted.
  installDriverMessageRewriter();
  installValidationMessageRewriter();
  client.setCapability('durable_spool', durable && !degraded);
  client.setCapability('source_maps_premapped', sourceMapsEnabled());
  // Fatal delivery is best effort without a persistent spool (serverless, ephemeral disks).
  client.setCapability('fatal_delivery', durable ? 'next_start' : 'best_effort');
  // Process listeners and the emergency directory only while consent is granted.
  const c = client;
  c.whenActive(() => processCapture(c, options, durable));
  return client;
}

function processCapture(client: ArgusClient, options: NodeOptions, durable: boolean): Unsubscribe | undefined {
  if (options.captureProcessErrors !== false) {
    let emergencyDir: string | false;
    if (options.emergencyDir !== undefined) emergencyDir = options.emergencyDir;
    else if (options.spoolDir) emergencyDir = path.join(options.spoolDir, 'emergency');
    else {
      const scope = Math.floor(hashToUnit(`${options.dsn ?? options.endpoint ?? ''}|${options.ingestKey ?? ''}`) * 0xffffffff).toString(36);
      emergencyDir = path.join(os.tmpdir(), `argus-emergency-${scope}`);
    }
    try {
      const rejections = options.unhandledRejections;
      const undo = installProcessCapture(client, rejections ? { emergencyDir, unhandledRejections: rejections } : { emergencyDir });
      if (emergencyDir) void drainEmergencyRecords(client, emergencyDir, { durable }).catch(() => client.health.sdkError());
      return undo;
    } catch {
      client.health.sdkError();
    }
  } else {
    client.setCapability('uncaught_exception', false);
    client.setCapability('unhandled_rejection', 'not_covered');
  }
  return undefined;
}

/** Removes process listeners and stops the client (events stay in the spool). */
export function close(): void {
  getClient()?.close();
}

export { runWithContext, getContext, setContext, getErrorContext, withOperation } from './context';
export type { ArgusContext } from './context';
export { FileSpool } from './file-spool';
export { installProcessCapture, drainEmergencyRecords, unhandledRejectionsMode, sourceMapsEnabled, EMERGENCY_STDERR_PREFIX } from './process';
export type { ProcessCaptureOptions } from './process';
export { monitor, checkIn, monitorSlug, CHECKIN_EVENT_NAME } from './monitor';
export { expectOutcome, fulfilOutcome, defineOutcome, outcomeWithinMs, OUTCOME_EVENT_NAME } from './outcome';
export type { ExpectOptions, FulfilOptions, Outcome, OutcomeValue, OutcomeValues } from './outcome';
export type { MonitorSchedule, MonitorTolerances, CheckInStatus, CheckInOptions } from './monitor';
export { startSpan, withSpan, wrapHttpHandler, wrapFetchHandler, extractTraceContext, getTraceparent, getHeader } from './spans';
export type { SpanHandle, SpanOptions, HeadersLike } from './spans';
export { handleVerifyRequest } from './verify';
export {
  identify,
  reset,
  track,
  captureException,
  captureMessage,
  breadcrumb,
  mark,
  getRecorder,
  setFlags,
  setFlag,
  clearFlags,
  getFlags,
  watchFlags,
  openFeatureHook,
  startOperation,
  flush,
  getHealth,
  getDiagnostics,
  getClient,
  emit,
  MemorySpool,
} from '@getargus/core';
export type {
  ArgusClient,
  ArgusOptions,
  ArgusEvent,
  CaptureOptions,
  TrackOptions,
  OperationHandle,
  OperationOptions,
  WithOperationOptions,
  HealthSnapshot,
  SdkDiagnostics,
  DiagnosticProblem,
  RecorderOptions,
  RecorderSnapshot,
  RecorderSummary,
  FlagSource,
  FlagVariant,
  Flags,
} from '@getargus/core';
