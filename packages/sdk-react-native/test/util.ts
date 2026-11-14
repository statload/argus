import type { ArgusClient } from '@getargus/core';
import { FakeTransport } from '../../sdk-core/test/helpers';
import { init, type NativeDrainedReport, type NativeModuleLike, type ReactNativeOptions, type SqlDriver, type SqlValue } from '../src/index';

export { FakeTransport, networkError, respond, status } from '../../sdk-core/test/helpers';

export const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

/** `init` with every platform hook switched off unless a test turns it on. */
export function start(over: Partial<ReactNativeOptions> = {}): { client: ArgusClient; transport: FakeTransport; events: () => Promise<FakeTransport['events']> } {
  const transport = (over.transport as FakeTransport | undefined) ?? new FakeTransport();
  const { runtime, collect, ...rest } = over;
  const client = init({
    transport,
    endpoint: 'https://ingest.argus.test',
    healthIntervalMs: 0,
    sessions: false,
    persist: false,
    native: null,
    mobileVitals: false,
    runtime: { errorUtils: null, hermesInternal: null, appState: null, networkHost: {}, ...runtime },
    collect: { lifecycle: false, ...collect },
    ...rest,
  });
  const events = async () => {
    await client.flush();
    return transport.events;
  };
  return { client, transport, events };
}

/* ------------------------------------------------------------ node:sqlite */

interface DatabaseSyncLike {
  prepare(sql: string): { run(...params: SqlValue[]): unknown; all(...params: SqlValue[]): unknown[] };
  close(): void;
}

/** The spool's SQL on a real SQLite engine (Node's built-in), through the same driver interface the app uses. */
export function nodeSqliteDriver(path = ':memory:'): SqlDriver & { statements: string[]; failNext?: RegExp } {
  const sqlite = (process as unknown as { getBuiltinModule(id: string): { DatabaseSync: new (path: string) => DatabaseSyncLike } }).getBuiltinModule('node:sqlite');
  const db = new sqlite.DatabaseSync(path);
  const driver: SqlDriver & { statements: string[]; failNext?: RegExp } = {
    statements: [],
    async exec(sql, params = []) {
      driver.statements.push(sql);
      if (driver.failNext?.test(sql)) {
        delete driver.failNext;
        throw new Error('disk I/O error');
      }
      db.prepare(sql).run(...params);
    },
    async query(sql, params = []) {
      driver.statements.push(sql);
      return db.prepare(sql).all(...params) as Record<string, unknown>[];
    },
    async close() {
      db.close();
    },
  };
  return driver;
}

/* ------------------------------------------------------------ fake native */

export class FakeNative implements NativeModuleLike {
  calls: string[] = [];
  contexts: { patch: Record<string, unknown>; critical: boolean }[] = [];
  acked: string[][] = [];
  available = true;
  runInfo = { process_run_id: 'run-current', installation_id: 'inst-1', platform: 'ios', native_capture_installed: true, installed_before_js: true } as Record<string, unknown>;
  /** Hook invoked inside resetIdentity, to observe JS state at that moment. */
  onReset?: () => void;
  failAck = false;
  /** `getCaptureHealth().counters`: monotonic per process, like the native ones. */
  counters: Record<string, number> = {};

  /** The device report store: survives "restarts" as long as the same instance is reused. */
  constructor(public reports: FakeReport[] = []) {}

  isAvailable(): boolean {
    return this.available;
  }
  async install() {
    this.calls.push('install');
    return this.runInfo;
  }
  async getRunInfo() {
    this.calls.push('getRunInfo');
    return this.runInfo;
  }
  async persistContext(patch: Record<string, unknown>, options?: { critical?: boolean }) {
    this.calls.push('persistContext');
    this.contexts.push({ patch, critical: options?.critical === true });
    return { durable: options?.critical === true };
  }
  async resetIdentity() {
    this.calls.push('resetIdentity');
    this.onReset?.();
    return { durable: true };
  }
  async drainReports() {
    this.calls.push('drainReports');
    return this.reports.map((r) => ({ ...r }));
  }
  async ackReports(ids: string[]) {
    this.calls.push('ackReports');
    if (this.failAck) throw new Error('ERR_ARGUS_ACK');
    this.acked.push(ids);
    this.reports = this.reports.filter((r) => !ids.includes(r.event_id));
  }
  async getCaptureHealth() {
    return {
      platform: 'ios',
      capabilities: { ios_kscrash: true, android_uncaught: false, android_exit_info: false, android_tombstone: false },
      native_capture_installed: true,
      installed_before_js: true,
      pending_report_count: this.reports.length,
      crash_store_bytes: { collector: 10, context_sidecars: 5, total: 15 },
      counters: { ...this.counters },
      last_errors: [],
      collector: { name: 'kscrash', version: '2.0.0' },
    };
  }
}

/** A report as the module returns it: the two contract fields plus everything else, untyped. */
export type FakeReport = NativeDrainedReport & { [field: string]: any };

export function crashReport(id: string, over: Record<string, unknown> = {}): FakeReport {
  return {
    event_id: id,
    occurred_at: new Date(Date.now() - 60_000).toISOString(),
    process_run_id: 'run-crashed',
    session_id: 'session-crashed',
    subject_id: 'user-crashed',
    artifact_set_id: 'ios-1.0.0-1-embedded',
    release: 'app@1.0.0+1',
    platform: 'ios',
    device: { os: 'iOS', os_version: '19.1', model: 'iPhone17,1', arch: 'arm64' },
    app: { version: '1.0.0', build: '1' },
    report: { format: 'kscrash_json', version: '2.0.0', payload: { crash: { error: { type: 'signal' } } } },
    crash_context: { context_revision: 3, identity_epoch: 1, collector_report_id: `r-${id}`, installation_id: 'inst-1', uncertain: false },
    disposition: 'crash',
    uncertain_reasons: [],
    report_trimmed: false,
    ...over,
  };
}

/* --------------------------------------------------------------- fake XHR */

type Listener = () => void;

export interface FakeXhrInstance {
  method: string;
  url: string;
  requestHeaders: Record<string, string>;
  status: number;
  responseText: string;
  respond(status: number, headers?: Record<string, string>, body?: string): void;
  fail(kind?: 'error' | 'abort' | 'timeout'): void;
}

/** A fresh XMLHttpRequest class per test plus a `fetch` implemented on top of it (as in React Native). */
export function fakeNetworkHost() {
  const sent: FakeXhrInstance[] = [];
  let auto: ((xhr: FakeXhrInstance) => void) | undefined;
  class FakeXHR implements FakeXhrInstance {
    method = '';
    url = '';
    requestHeaders: Record<string, string> = {};
    status = 0;
    responseText = '';
    responseHeaders: Record<string, string> = {};
    listeners: Record<string, Listener[]> = {};
    open(method: string, url: string): void {
      this.method = method;
      this.url = url;
    }
    setRequestHeader(name: string, value: string): void {
      this.requestHeaders[name.toLowerCase()] = value;
    }
    addEventListener(type: string, fn: Listener): void {
      (this.listeners[type] ??= []).push(fn);
    }
    getResponseHeader(name: string): string | null {
      return this.responseHeaders[name.toLowerCase()] ?? null;
    }
    send(_body?: unknown): void {
      sent.push(this);
      if (auto) queueMicrotask(() => auto!(this));
    }
    fire(type: string): void {
      for (const l of this.listeners[type] ?? []) l();
    }
    respond(status: number, headers: Record<string, string> = {}, body = ''): void {
      this.status = status;
      this.responseText = body;
      this.responseHeaders = Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), v]));
      this.fire('load');
      this.fire('loadend');
    }
    fail(kind: 'error' | 'abort' | 'timeout' = 'error'): void {
      this.fire(kind);
      this.fire('loadend');
    }
  }
  const host = {
    XMLHttpRequest: FakeXHR as unknown,
    /** whatwg-fetch style: the XHR is created, opened and sent synchronously inside fetch(). */
    fetch: ((url: string, init: { method?: string; headers?: Record<string, string>; body?: unknown } = {}) =>
      new Promise((resolve, reject) => {
        const xhr = new FakeXHR();
        xhr.open(init.method ?? 'GET', String(url));
        for (const [k, v] of Object.entries(init.headers ?? {})) xhr.setRequestHeader(k, v);
        xhr.addEventListener('loadend', () => {
          if (xhr.status === 0) return reject(new TypeError('Network request failed'));
          resolve({ status: xhr.status, ok: xhr.status >= 200 && xhr.status < 300, headers: { get: (n: string) => xhr.getResponseHeader(n) }, text: async () => xhr.responseText, json: async () => JSON.parse(xhr.responseText) as unknown });
        });
        xhr.send(init.body);
      })) as unknown,
  };
  return { host, sent, FakeXHR, autoRespond: (fn: (xhr: FakeXhrInstance) => void) => (auto = fn) };
}
