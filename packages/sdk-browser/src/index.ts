/**
 * @getargus/browser — wires @getargus/core to the browser: IndexedDB spool (memory fallback),
 * fetch/gzip transport with keepalive/beacon flush, and the automatic collectors.
 */
import {
  FallbackSpool,
  LIMITS,
  eventsEndpoint,
  getClient,
  hashToUnit,
  init as coreInit,
  parseDsn,
  type ArgusClient,
  type ArgusOptions,
  type FetchLike,
  type FlushLock,
  type Lifecycle,
  type PersistedSession,
  type SessionStore,
  type Unsubscribe,
} from '@getargus/core';
import { installErrorCollectors } from './collectors/errors';
import { installNavigationCollector } from './collectors/navigation';
import { installNetworkCollectors, type NetworkCollectorOptions } from './collectors/network';
import { installWebVitalsCollector, webVitalsSupported, type WebVitalsOptions } from './collectors/web-vitals';
import { IndexedDbSpool } from './idb-spool';
import { installRecorderTail, restoreRecorderTail } from './recorder-tail';
import { createBrowserTransport } from './transport';

export const SDK_NAME = 'argus-browser';
export const SDK_VERSION = '0.6.0-rc.0';

export interface BrowserOptions extends ArgusOptions {
  /** Persist the queue in IndexedDB. Default true; failures fall back to memory (see health). */
  persist?: boolean;
  /** Toggle individual collectors. All default to true. */
  collect?: {
    errors?: boolean;
    unhandledRejections?: boolean;
    resourceErrors?: boolean;
    fetch?: boolean;
    xhr?: boolean;
    navigation?: boolean;
    lifecycle?: boolean;
    /** `network.offline` / `network.online` state marks in the flight recorder. Default true. */
    connectivity?: boolean;
  };
  /**
   * Carry the newest flight recorder entries over a full page load of the same tab and session
   * (one bounded `sessionStorage` write on `pagehide`). Default true.
   */
  recorderTail?: boolean;
  /** Additional hosts whose host/route may appear in network events. */
  networkHosts?: NetworkCollectorOptions['networkHosts'];
  ignoreUrls?: NetworkCollectorOptions['ignoreUrls'];
  /**
   * Web Vitals (LCP, CLS, INP, TTFB, FCP) + page-load timing, one event per page view.
   * Default on; `{ sampleRate }` limits it to a share of sessions. No-op without PerformanceObserver.
   */
  webVitals?: boolean | WebVitalsOptions;
}

const SESSION_KEY = 'argus.session.v1';

/** sessionStorage-backed session so a reload continues the same product session. */
export function createSessionStore(win: Window = window): SessionStore {
  return {
    load(): PersistedSession | null {
      try {
        const raw = win.sessionStorage.getItem(SESSION_KEY);
        return raw ? (JSON.parse(raw) as PersistedSession) : null;
      } catch {
        return null;
      }
    },
    save(s: PersistedSession): void {
      try {
        win.sessionStorage.setItem(SESSION_KEY, JSON.stringify(s));
      } catch {
        /* storage blocked: sessions simply do not survive a reload */
      }
    },
  };
}

export function createLifecycle(win: Window = window): Lifecycle {
  const doc = win.document;
  const on = (target: EventTarget, type: string, fn: () => void): Unsubscribe => {
    target.addEventListener(type, fn);
    return () => target.removeEventListener(type, fn);
  };
  return {
    onBackground(cb) {
      // pagehide + hidden are the last reliable signals; `unload` is not used (breaks bfcache).
      const a = on(win, 'pagehide', cb);
      const b = on(doc, 'visibilitychange', () => {
        if (doc.visibilityState === 'hidden') cb();
      });
      return () => (a(), b());
    },
    onForeground(cb) {
      const a = on(win, 'pageshow', cb);
      const b = on(doc, 'visibilitychange', () => {
        if (doc.visibilityState === 'visible') cb();
      });
      return () => (a(), b());
    },
    onOnline: (cb) => on(win, 'online', cb),
  };
}

/** Web Locks based flush ownership so several tabs sharing one IndexedDB spool do not double-send. */
export function createFlushLock(name: string, win: Window = window): FlushLock | undefined {
  const locks = (win.navigator as Navigator & { locks?: LockManager }).locks;
  if (!locks || typeof locks.request !== 'function') return undefined;
  return async (run) => {
    let ran = false;
    await locks.request(name, { ifAvailable: true }, async (lock) => {
      if (!lock) return;
      ran = true;
      await run();
    });
    return ran;
  };
}

let teardown: Unsubscribe[] = [];

/**
 * Initialises the browser SDK. Call as early as possible (before the framework boots) so the
 * global error/rejection listeners are in place. Safe to call on the server (returns a
 * disabled client) and never throws.
 */
export function init(options: BrowserOptions): ArgusClient {
  for (const t of teardown.splice(0)) {
    try {
      t();
    } catch {
      /* ignore */
    }
  }
  if (typeof window === 'undefined' || typeof document === 'undefined') {
    return coreInit({ ...options, enabled: false });
  }
  const win = window;
  let client: ArgusClient;
  let storageError = false;
  try {
    const opts: ArgusOptions = { platform: 'web', sdk: { name: SDK_NAME, version: SDK_VERSION }, ...options };
    let scope = 'default';
    if (!opts.transport) {
      let base = options.endpoint;
      let key = options.ingestKey;
      if (options.dsn) ({ base, key } = parseDsn(options.dsn));
      // Capture the native fetch BEFORE the network collector patches it.
      const nativeFetch = (options.fetch ?? (win.fetch ? win.fetch.bind(win) : undefined)) as FetchLike | undefined;
      if (base && key && nativeFetch) {
        scope = Math.floor(hashToUnit(`${base}|${key}`) * 0xffffffff).toString(36);
        const nav = win.navigator;
        const transportOpts = { endpoint: eventsEndpoint(base), ingestKey: key, fetch: nativeFetch };
        opts.transport = createBrowserTransport(
          typeof nav.sendBeacon === 'function' ? { ...transportOpts, sendBeacon: (u: string, d: Blob) => nav.sendBeacon(u, d) } : transportOpts,
        );
        opts.endpoint = base;
      }
    }
    if (!opts.spool && options.persist !== false) {
      opts.spool = new FallbackSpool(IndexedDbSpool.open(`argus-spool-${scope}`), {
        onDegrade: () => {
          storageError = true;
          coreClient()?.setCapability('durable_spool', false);
        },
      });
      if (!opts.flushLock) {
        const lock = createFlushLock(`argus-flush-${scope}`, win);
        if (lock) opts.flushLock = lock;
      }
    }
    opts.sessionStore ??= createSessionStore(win);
    opts.lifecycle ??= createLifecycle(win);
    client = coreInit(opts);
    if (client.enabled && options.recorderTail !== false) {
      // Before any collector records: what the previous document left comes first.
      let session;
      try {
        session = opts.sessions === false ? undefined : opts.sessionStore.load();
      } catch {
        session = undefined;
      }
      const restored = restoreRecorderTail(client, win, session, opts.sessionTimeoutMs ?? LIMITS.SESSION_TIMEOUT_MS);
      if (restored > 0) client.setCapability('recorder_restored', restored);
    }
  } catch {
    return coreInit({ ...options, enabled: false });
  }
  const coreClient = (): ArgusClient | undefined => client;
  if (!client.enabled) return client;

  const doc = document;
  const collect = options.collect ?? {};
  const cap = (name: string, value: boolean | string): void => client.setCapability(name, value);
  cap('durable_spool', options.persist !== false && !options.spool ? !storageError : options.spool !== undefined);
  cap('gzip', typeof CompressionStream !== 'undefined');
  cap('beacon', typeof win.navigator.sendBeacon === 'function');
  const safely = (name: string, enabled: boolean, install: () => Unsubscribe): void => {
    if (!enabled) return cap(name, false);
    try {
      teardown.push(install());
      cap(name, true);
    } catch {
      client.health.sdkError();
      cap(name, false);
    }
  };
  safely('errors', collect.errors !== false, () =>
    installErrorCollectors(client, { unhandledRejections: collect.unhandledRejections !== false, resourceErrors: collect.resourceErrors !== false }, win),
  );
  cap('unhandled_rejections', collect.errors !== false && collect.unhandledRejections !== false && 'onunhandledrejection' in win);
  safely('network', collect.fetch !== false || collect.xhr !== false, () => {
    const net: NetworkCollectorOptions = { fetch: collect.fetch !== false, xhr: collect.xhr !== false };
    if (options.networkHosts) net.networkHosts = options.networkHosts;
    if (options.ignoreUrls) net.ignoreUrls = options.ignoreUrls;
    return installNetworkCollectors(client, net, win as Window & typeof globalThis);
  });
  safely('navigation', collect.navigation !== false, () => installNavigationCollector(client, win));
  safely('lifecycle', collect.lifecycle !== false, () => {
    client.emit({ kind: 'lifecycle', name: 'app.cold_start', level: 'info' });
    const onVisibility = (): void => {
      client.emit({ kind: 'lifecycle', name: document.visibilityState === 'hidden' ? 'app.background' : 'app.foreground', level: 'info' });
    };
    // Capture: queued before the client's own background flush (registered earlier on the same
    // target), so the going-away request of this turn carries it.
    document.addEventListener('visibilitychange', onVisibility, true);
    return () => document.removeEventListener('visibilitychange', onVisibility, true);
  });
  safely('connectivity', collect.connectivity !== false, () => {
    // State marks, not events: they cost nothing unless an error follows, and "the device was
    // offline when it failed" is the first thing asked about a failed request.
    const offline = (): void => client.mark('network.offline');
    const online = (): void => client.mark('network.online');
    win.addEventListener('offline', offline);
    win.addEventListener('online', online);
    return () => {
      win.removeEventListener('offline', offline);
      win.removeEventListener('online', online);
    };
  });
  const consoleLevels = options.recorder?.console;
  safely('recorder_console', consoleLevels !== undefined && consoleLevels !== false, () =>
    client.captureConsole(win.console as unknown as { error?: (...a: unknown[]) => void; warn?: (...a: unknown[]) => void }, consoleLevels === true || !consoleLevels ? ['error', 'warn'] : consoleLevels),
  );
  safely('recorder_tail', options.recorderTail !== false, () => installRecorderTail(client, win));
  // A Content-Security-Policy without the Argus origin in connect-src fails every send with an
  // error the page cannot tell from CORS or offline; the violation event names it (G5).
  const ingest = /^\w+:\/\/[^/]+/.exec(client.ingestUrl ?? '')?.[0];
  if (ingest) {
    const onViolation = (e: SecurityPolicyViolationEvent): void => {
      if (typeof e.blockedURI !== 'string' || !e.blockedURI.startsWith(ingest)) return;
      client.setCapability('csp_blocked', String(e.effectiveDirective || e.violatedDirective || 'connect-src').slice(0, 40));
      client.health.failure('network', 'csp');
    };
    doc.addEventListener('securitypolicyviolation', onViolation);
    teardown.push(() => doc.removeEventListener('securitypolicyviolation', onViolation));
  }
  // After navigation/lifecycle: their first events have created the session the sampling hashes.
  const vitals = options.webVitals ?? true;
  safely('web_vitals', vitals !== false && webVitalsSupported(win), () => installWebVitalsCollector(client, vitals === true ? {} : (vitals as WebVitalsOptions), win));
  return client;
}

/** Removes every listener/patch installed by `init` and stops the client. */
export function close(): void {
  for (const t of teardown.splice(0)) {
    try {
      t();
    } catch {
      /* ignore */
    }
  }
  teardown = [];
  getClient()?.close();
}


export { IndexedDbSpool } from './idb-spool';
export { installRecorderTail, saveRecorderTail, restoreRecorderTail, RECORDER_TAIL_KEY, RECORDER_TAIL_MAX_ENTRIES, RECORDER_TAIL_MAX_BYTES } from './recorder-tail';
export { createBrowserTransport, gzip, KEEPALIVE_MAX_BYTES } from './transport';
export type { BrowserTransportOptions } from './transport';
export { installErrorCollectors } from './collectors/errors';
export { installNetworkCollectors } from './collectors/network';
export type { NetworkCollectorOptions } from './collectors/network';
export { installNavigationCollector, currentRoute } from './collectors/navigation';
export { installWebVitalsCollector, rateVital, webVitalsSupported, VITAL_THRESHOLDS, WEB_VITALS_EVENT } from './collectors/web-vitals';
export type { WebVitalsOptions, VitalName, VitalRating } from './collectors/web-vitals';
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
  withOperation,
  flush,
  getHealth,
  getDiagnostics,
  getClient,
  emit,
  linkErrorToResponse,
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
