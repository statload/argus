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
import { deviceContext } from './device';
import { installInteractionCollector } from './collectors/interactions';
import { installNavigationCollector } from './collectors/navigation';
import { installNetworkCollectors, type NetworkCollectorOptions } from './collectors/network';
import { installWebVitalsCollector, webVitalsSupported, type WebVitalsOptions } from './collectors/web-vitals';
import { IndexedDbSpool } from './idb-spool';
import { RECORDER_TAIL_KEY, installRecorderTail, restoreRecorderTail } from './recorder-tail';
import { createBrowserTransport } from './transport';

export const SDK_NAME = 'argus-browser';
export const SDK_VERSION = '0.8.0';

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
    /**
     * Reproduction context on every event's `device`: the language tag, the time zone, the
     * browser family with its major version and the effective connection type. Default true;
     * what the app passes in `device` wins.
     */
    deviceContext?: boolean;
    /** Clicks, submits, field changes (kind and length only), named keys, in the flight recorder. Default true; `data-argus-ignore` excludes an element. */
    interactions?: boolean;
  };
  /** The app's test id attribute. Default `data-testid`. */
  testIdAttribute?: string;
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

/**
 * Initialises the browser SDK. Call as early as possible (before the framework boots) so the
 * global error/rejection listeners are in place. Safe to call on the server (returns a
 * disabled client) and never throws.
 *
 * Disabled (no DSN, `enabled: false`) or with consent withheld it installs nothing and touches no
 * storage: the IndexedDB queue is opened by the first delivery of an active client, and the
 * collectors are installed when consent is granted (README, "What the SDK stores on the device").
 */
export function init(options: BrowserOptions): ArgusClient {
  // Before the native fetch is captured below: the previous client's patches are removed first.
  close();
  if (typeof window === 'undefined' || typeof document === 'undefined') {
    return coreInit({ ...options, enabled: false });
  }
  const win = window;
  let client: ArgusClient | undefined;
  let storageError = false;
  let spoolName: string | undefined;
  let opts: ArgusOptions;
  try {
    opts = { platform: 'web', sdk: { name: SDK_NAME, version: SDK_VERSION }, ...options };
    // Read-only lookups of navigator / Intl: nothing is stored, nothing is installed.
    if (options.collect?.deviceContext !== false) opts.device = { ...deviceContext(win.navigator), ...options.device };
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
      const name = (spoolName = `argus-spool-${scope}`);
      // Opened by the first spool operation of an active client, not here.
      opts.spool = new FallbackSpool(() => IndexedDbSpool.open(name), {
        onDegrade: () => {
          storageError = true;
          client?.setCapability('durable_spool', false);
        },
        discard: () => IndexedDbSpool.delete(name),
      });
      if (!opts.flushLock) {
        const lock = createFlushLock(`argus-flush-${scope}`, win);
        if (lock) opts.flushLock = lock;
      }
    }
    opts.sessionStore ??= createSessionStore(win);
    opts.lifecycle ??= createLifecycle(win);
    client = coreInit(opts);
  } catch {
    return coreInit({ ...options, enabled: false });
  }
  const c = client;
  if (!c.enabled) {
    // SDK versions before this one created the database although they were disabled: an empty one goes.
    if (spoolName) void IndexedDbSpool.removeIfEmpty(spoolName);
    return c;
  }
  if (!c.active) forget(win);
  let first = true;
  c.whenActive(() => {
    const undo = activate(c, options, opts, win, first, () => storageError);
    first = false;
    return () => {
      undo();
      if (c.getConsent() === 'withheld') forget(win);
    };
  });
  return c;
}

/** Consent withheld: the session id and the recorder tail leave `sessionStorage`. */
function forget(win: Window): void {
  try {
    win.sessionStorage.removeItem(SESSION_KEY);
    win.sessionStorage.removeItem(RECORDER_TAIL_KEY);
  } catch {
    /* storage blocked: nothing was stored either */
  }
}

/** Installs the collectors of an active client; returns what removes them. */
function activate(client: ArgusClient, options: BrowserOptions, opts: ArgusOptions, win: Window & typeof globalThis, first: boolean, storageError: () => boolean): Unsubscribe {
  const teardown: Unsubscribe[] = [];
  const doc = win.document;
  const collect = options.collect ?? {};
  const cap = (name: string, value: boolean | string | number): void => client.setCapability(name, value);
  if (options.recorderTail !== false) {
    // Before any collector records: what the previous document left comes first.
    let session;
    try {
      session = opts.sessions === false ? undefined : opts.sessionStore!.load();
    } catch {
      session = undefined;
    }
    const restored = restoreRecorderTail(client, win, session, opts.sessionTimeoutMs ?? LIMITS.SESSION_TIMEOUT_MS);
    if (restored > 0) cap('recorder_restored', restored);
  }
  cap('durable_spool', options.persist !== false && !options.spool ? !storageError() : options.spool !== undefined);
  cap('gzip', typeof CompressionStream !== 'undefined');
  cap('beacon', typeof win.navigator.sendBeacon === 'function');
  const safely = (name: string, enabled: boolean, install: () => Unsubscribe | void): void => {
    if (!enabled) return cap(name, false);
    try {
      const undo = install();
      if (undo) teardown.push(undo);
      cap(name, true);
    } catch {
      client.health.sdkError();
      cap(name, false);
    }
  };
  const on = <E extends Event>(target: EventTarget, type: string, fn: (e: E) => void, capture?: boolean): void => {
    target.addEventListener(type, fn as EventListener, capture);
    teardown.push(() => target.removeEventListener(type, fn as EventListener, capture));
  };
  safely('errors', collect.errors !== false, () =>
    installErrorCollectors(client, { unhandledRejections: collect.unhandledRejections !== false, resourceErrors: collect.resourceErrors !== false }, win),
  );
  cap('unhandled_rejections', collect.errors !== false && collect.unhandledRejections !== false && 'onunhandledrejection' in win);
  safely('network', collect.fetch !== false || collect.xhr !== false, () => {
    const net: NetworkCollectorOptions = { fetch: collect.fetch !== false, xhr: collect.xhr !== false };
    if (options.networkHosts) net.networkHosts = options.networkHosts;
    if (options.ignoreUrls) net.ignoreUrls = options.ignoreUrls;
    return installNetworkCollectors(client, net, win);
  });
  safely('navigation', collect.navigation !== false, () => installNavigationCollector(client, win));
  safely('interactions', collect.interactions !== false, () => installInteractionCollector(client, win, options.testIdAttribute));
  safely('lifecycle', collect.lifecycle !== false, () => {
    // Once per page: consent granted later in the page is not a second start.
    if (first) client.emit({ kind: 'lifecycle', name: 'app.cold_start', level: 'info' });
    // Capture: queued before the client's own background flush (registered earlier on the same
    // target), so the going-away request of this turn carries it.
    on(doc, 'visibilitychange', () => client.emit({ kind: 'lifecycle', name: doc.visibilityState === 'hidden' ? 'app.background' : 'app.foreground', level: 'info' }), true);
  });
  safely('connectivity', collect.connectivity !== false, () => {
    // State marks, not events: they cost nothing unless an error follows, and "the device was
    // offline when it failed" is the first thing asked about a failed request.
    on(win, 'offline', () => client.mark('network.offline'));
    on(win, 'online', () => client.mark('network.online'));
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
    on(doc, 'securitypolicyviolation', (e: SecurityPolicyViolationEvent) => {
      if (typeof e.blockedURI !== 'string' || !e.blockedURI.startsWith(ingest)) return;
      cap('csp_blocked', String(e.effectiveDirective || e.violatedDirective || 'connect-src').slice(0, 40));
      client.health.failure('network', 'csp');
    });
  }
  // After navigation/lifecycle: their first events have created the session the sampling hashes.
  const vitals = options.webVitals ?? true;
  safely('web_vitals', vitals !== false && webVitalsSupported(win), () => installWebVitalsCollector(client, vitals === true ? {} : (vitals as WebVitalsOptions), win));
  return () => {
    for (const t of teardown.splice(0).reverse()) {
      try {
        t();
      } catch {
        /* ignore */
      }
    }
  };
}

/** Removes every listener/patch installed by `init` and stops the client. */
export function close(): void {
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
export { installInteractionCollector, describeTarget } from './collectors/interactions';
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
  setConsent,
} from '@getargus/core';
export type {
  ArgusClient,
  ArgusOptions,
  ArgusEvent,
  ConsentState,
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
