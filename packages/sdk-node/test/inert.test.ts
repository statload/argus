import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { setClient, setConsent } from '@getargus/core';
import { instrumentBullmq, instrumentWorker } from '../src/bullmq';
import { instrumentHttp } from '../src/http-client';
import { captureException, close, flush, getHealth, init } from '../src/index';
import { instrumentPg } from '../src/pg';
import { instrumentPostgres } from '../src/postgres';
import { instrumentRedis } from '../src/redis';

/**
 * A disabled Node SDK (no DSN, `enabled: false`) and one whose consent is withheld must be inert:
 * no spool or emergency directory created, no process listener, no timer, no request — and the
 * instrument functions patch nothing for an SDK that `init` found disabled (patches made before
 * that `init` are removed).
 */
const realSetTimeout = globalThis.setTimeout;
const tick = (ms = 0) => new Promise((r) => realSetTimeout(r, ms));
const DSN = 'https://argus_pk_test@ingest.argus.test';
const EVENTS = ['uncaughtExceptionMonitor', 'unhandledRejection', 'rejectionHandled', 'uncaughtException', 'beforeExit', 'exit', 'SIGTERM'] as const;

function fakeModules() {
  const pg = { Client: class { query() {} }, Pool: class { connect() {} } };
  const Redis = class { sendCommand() {} };
  class Query {
    handle() {}
  }
  const sql = { unsafe: () => new Query() };
  const bullmq = {
    Worker: class { emit() { return true; } callProcessJob() {} },
    Queue: class { add() {} addBulk() {} },
    FlowProducer: class { add() {} addBulk() {} },
  };
  const worker = { name: 'w', emit: () => true, on() {} };
  const snapshot = () => ({
    pgQuery: pg.Client.prototype.query,
    pgConnect: pg.Pool.prototype.connect,
    redis: Redis.prototype.sendCommand,
    postgres: Query.prototype.handle,
    workerEmit: bullmq.Worker.prototype.emit,
    workerCall: bullmq.Worker.prototype.callProcessJob,
    queueAdd: bullmq.Queue.prototype.add,
    flowAdd: bullmq.FlowProducer.prototype.add,
    oneWorker: worker.emit,
    fetch: globalThis.fetch,
    httpRequest: http.request,
    httpsGet: https.get,
  });
  const instrumentAll = () => {
    instrumentPg(pg);
    instrumentRedis(Redis);
    instrumentPostgres(sql);
    undo.push(instrumentBullmq(bullmq as never), instrumentWorker(worker as never), instrumentHttp());
  };
  return { snapshot, instrumentAll };
}

function probe() {
  const listeners = Object.fromEntries(EVENTS.map((e) => [e, process.listenerCount(e)]));
  const timers = { timeout: vi.spyOn(globalThis, 'setTimeout'), interval: vi.spyOn(globalThis, 'setInterval') };
  const fetchSpy = vi.fn(async () => new Response('{}'));
  const consoleBefore = { error: console.error, warn: console.warn };
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-inert-'));
  const spoolDir = path.join(dir, 'spool');
  const emergencyBefore = fs.readdirSync(os.tmpdir()).filter((n) => n.startsWith('argus-emergency-'));
  const touched = (): string[] => {
    const out: string[] = [];
    for (const e of EVENTS) if (process.listenerCount(e) !== listeners[e]) out.push(`process.${e} listeners ${listeners[e]} → ${process.listenerCount(e)}`);
    const t = [...timers.timeout.mock.calls, ...timers.interval.mock.calls].filter((c) => typeof c[1] === 'number' && c[1] > 0).length;
    if (t) out.push(`${t} timer(s)`);
    if (fetchSpy.mock.calls.length) out.push(`${fetchSpy.mock.calls.length} request(s)`);
    if (fs.existsSync(spoolDir)) out.push('spool directory created');
    const emergency = fs.readdirSync(os.tmpdir()).filter((n) => n.startsWith('argus-emergency-') && !emergencyBefore.includes(n));
    if (emergency.length) out.push(`emergency directory ${emergency.join(',')}`);
    if (console.error !== consoleBefore.error || console.warn !== consoleBefore.warn) out.push('console patched');
    return out;
  };
  const cleanup = () => fs.rmSync(dir, { recursive: true, force: true });
  return { touched, fetchSpy, spoolDir, cleanup, timers };
}

let cleanup: (() => void) | undefined;
/** What the tests patched: removed after each, so no test sees another's patches. */
const undo: (() => void)[] = [];
afterEach(() => {
  for (const u of undo.splice(0)) u();
  close();
  setClient(undefined);
  vi.restoreAllMocks();
  cleanup?.();
  cleanup = undefined;
});

describe('a disabled Node SDK is inert', () => {
  for (const [name, over] of [
    ['no DSN', {}],
    ['enabled: false', { dsn: DSN, enabled: false }],
    ['consent withheld', { dsn: DSN, consent: 'withheld' }],
  ] as const) {
    it(`${name}: no directory, process listener, timer, patch or request`, async () => {
      const p = probe();
      cleanup = p.cleanup;
      const m = fakeModules();
      const before = m.snapshot();
      const client = init({ ...over, spoolDir: p.spoolDir, fetch: p.fetchSpy as never, recorder: { console: true } });
      expect(client.enabled).toBe(name === 'consent withheld');
      // Instrumented after init, the usual order in a Next route or a worker module.
      m.instrumentAll();
      captureException(new Error('x'));
      await flush();
      await getHealth();
      await tick(20);
      expect(p.touched()).toEqual([]);
      if (name !== 'consent withheld') expect(m.snapshot()).toEqual(before);
    });
  }

  it('patches made before a disabled init are removed by it; before an enabled init they stay', async () => {
    const m = fakeModules();
    const before = m.snapshot();
    m.instrumentAll();
    const patched = m.snapshot();
    for (const k of Object.keys(before) as (keyof typeof before)[]) if (k !== 'oneWorker') expect(patched[k], k).not.toBe(before[k]);
    init({});
    expect(m.snapshot()).toEqual({ ...before, oneWorker: patched.oneWorker });

    close();
    setClient(undefined);
    const again = fakeModules();
    again.instrumentAll();
    const kept = again.snapshot();
    init({ dsn: DSN, fetch: (async () => new Response('{}')) as never, captureProcessErrors: false, healthIntervalMs: 0 });
    expect(again.snapshot()).toEqual(kept);
  });
});

describe('Node consent withdrawn / close', () => {
  it('withdrawn after it was granted: process listeners and timers go; granted again they come back', async () => {
    const p = probe();
    cleanup = p.cleanup;
    const listeners = process.listenerCount('uncaughtExceptionMonitor');
    const client = init({ dsn: DSN, fetch: p.fetchSpy as never, spoolDir: p.spoolDir, healthIntervalMs: 60_000 });
    await flush();
    expect(client.active).toBe(true);
    expect(process.listenerCount('uncaughtExceptionMonitor')).toBe(listeners + 1);
    setConsent('withheld');
    await tick(20);
    expect(process.listenerCount('uncaughtExceptionMonitor')).toBe(listeners);
    // The queue directory goes with the queue.
    expect(fs.existsSync(path.join(p.spoolDir, 'events'))).toBe(false);
    setConsent('granted');
    expect(process.listenerCount('uncaughtExceptionMonitor')).toBe(listeners + 1);
    close();
    expect(process.listenerCount('uncaughtExceptionMonitor')).toBe(listeners);
  });
});
