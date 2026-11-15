/**
 * @getargus/react-native — wires @getargus/core to React Native / Hermes: SQLite spool (memory
 * fallback), un-instrumented fetch transport, JS error + rejection collectors with single
 * ownership, XHR network collector, AppState lifecycle and the bridge to native crash capture.
 */
import {
  FallbackSpool,
  LIMITS,
  MemorySpool,
  diagnose,
  diagnosticInput,
  getClient,
  init as coreInit,
  runInOperation,
  type SdkDiagnostics,
  type ArgusClient,
  type ArgusEvent,
  type ArgusOptions,
  type FetchLike,
  type HealthSnapshot,
  type OperationHandle,
  type Platform,
  type Spool,
  type Unsubscribe,
  type WithOperationOptions,
} from '@getargus/core';
import {
  installGlobalErrorHandler,
  installRejectionTracker,
  type ErrorUtilsLike,
  type HermesInternalLike,
  type RejectionTrackingModuleLike,
} from './errors';
import { injectedArtifactSetId, resolveAppInfo, resolveArtifactSetId, updatesLaunch, type UpdatesInfoLike } from './identity';
import { AppStateTracker, type AppStateLike } from './lifecycle';
import { AckObservingSpool, NativeBridge, type NativeModuleLike } from './native';
import { MmkvSpool, isMmkvLike, type MmkvLike } from './mmkv-spool';
import { DEFAULT_RECORDER_DATABASE_NAME, LazyRecorderStore, MmkvRecorderStore, SqliteRecorderStore } from './recorder-store';
import { NativeQueueSpool, nativeQueueOf } from './native-queue-spool';
import { installInteractionCapture } from './interactions';
import { installNetworkCollector, markOwnRequests, type NetworkCollectorOptions, type NetworkHost, type NetworkOwner } from './network';
import { loadExpoSqlite, loadNativeModule, loadReactNative } from './optional';
import { installMobileVitals, type MobileVitalsOptions } from './vitals';
import {
  SqliteSpool,
  expoSqliteDriver,
  isExpoSqliteDatabase,
  isSqlDriver,
  type ExpoSqliteDatabaseLike,
  type ExpoSqliteModuleLike,
  type SqlDriver,
} from './sqlite-spool';

export const SDK_NAME = 'argus-rn';
export const SDK_VERSION = '0.8.0';
export const DEFAULT_DATABASE_NAME = 'argus-spool.db';
export { NativeQueueSpool, nativeQueueOf, type NativeQueue } from './native-queue-spool';

export type SqliteSource = SqlDriver | ExpoSqliteDatabaseLike | ExpoSqliteModuleLike;

export interface ReactNativeOptions extends ArgusOptions {
  /** Persist the queue in SQLite. Default true; any failure falls back to memory (see health). */
  persist?: boolean;
  /**
   * Where the queue lives: a `SqlDriver`, an opened expo-sqlite database (use a dedicated one),
   * or the `expo-sqlite` module itself. When omitted, `expo-sqlite` is loaded if installed.
   */
  sqlite?: SqliteSource | Promise<SqliteSource>;
  /**
   * Keep the queue in this `react-native-mmkv` instance instead of SQLite (use a dedicated one:
   * `new MMKV({ id: 'argus-spool' })`). Wins over `sqlite`; `expo-sqlite` is then never opened.
   * See the README, "Choosing a queue".
   */
  mmkv?: MmkvLike | Promise<MmkvLike>;
  /** File name used when the SDK opens the database itself. Default `argus-spool.db`. */
  databaseName?: string;
  /** Cap for the spooled event payload bytes. Default 10 MiB. */
  maxSpoolBytes?: number;
  /**
   * Mirror the flight recorder and the flag evaluations to disk so a native crash report of this
   * run carries them on the next launch. Default true; needs the native module and a store
   * (`mmkv`, or SQLite — `sqlite` / `expo-sqlite`), and follows `persist`. Health says whether it
   * is on (`recorder_persist`). Entries are scrubbed before they are written and written in
   * batches (`recorder.persistIntervalMs`, default 1 s).
   */
  persistRecorder?: boolean;
  /** File name of the recorder database when the SDK opens it itself. Default `argus-recorder.db`. */
  recorderDatabaseName?: string;

  /** `@getargus/expo` (structural). Omit to load it if installed; `null` disables the native bridge. */
  native?: NativeModuleLike | null;
  /** Upper bound in ms between a non-critical context update and its native write (native default 500). */
  nativeContextDebounceMs?: number;
  /** expo-updates constants: pass `import * as Updates from 'expo-updates'`. */
  updates?: UpdatesInfoLike | null;

  collect?: {
    /** `ErrorUtils` global handler. Default true. */
    errors?: boolean;
    /** Promise rejection tracker. Default true. */
    unhandledRejections?: boolean;
    /** XHR / fetch collector. Default true. */
    network?: boolean;
    /** AppState foreground / background / cold start events. Default true. */
    lifecycle?: boolean;
    /** Drain and send native crash reports of previous runs. Default true. */
    nativeCrashes?: boolean;
    /**
     * Taps and committed text-field changes, value-free, recorded by `<ArgusTouchBoundary>` around
     * the app's root (README, "User interactions"). Default true; nothing is recorded without the
     * boundary.
     */
    interactions?: boolean;
  };
  networkHosts?: NetworkCollectorOptions['networkHosts'];
  ignoreUrls?: NetworkCollectorOptions['ignoreUrls'];
  requestIdHeader?: NetworkCollectorOptions['requestIdHeader'];
  /** See `GlobalHandlerOptions.fatalPersistTimeoutMs`. Default 300. */
  fatalPersistTimeoutMs?: number;
  /**
   * Mobile vitals: app start, screen transitions, JS-thread stalls and (with `@getargus/expo`)
   * main-thread hangs — one `app_start` event per start, one `screen_vitals` event per screen
   * view. Off by default until its cost on a device is measured (change record
   * `react-native-mobile-vitals-opt-in`): `true` turns it on, `{ sampleRate }` for a share of
   * sessions.
   */
  mobileVitals?: boolean | MobileVitalsOptions;

  /** Runtime objects. Defaults are taken from `globalThis` / `react-native`; override for tests or bare setups. */
  runtime?: {
    errorUtils?: ErrorUtilsLike | null;
    hermesInternal?: HermesInternalLike | null;
    /** Rejection tracking module for runtimes without Hermes' native Promise. */
    rejectionTracking?: RejectionTrackingModuleLike | null;
    appState?: AppStateLike | null;
    /** Object holding `XMLHttpRequest` and `fetch`. Default `globalThis`. */
    networkHost?: NetworkHost;
  };
}

interface Current {
  client: ArgusClient;
  /** The native bridge of the active client (undefined while disabled or consent is withheld). */
  bridge: NativeBridge | undefined;
  ready: Promise<void>;
  /** The native module, usable: consent reaches it also while no bridge runs. */
  native: NativeModuleLike | undefined;
}

let current: Current | undefined;

function teardownCurrent(): void {
  const c = current;
  current = undefined;
  // Closing the client undoes what its activation installed (hooks, bridge, AppState).
  c?.client.close();
}
async function resolveDriver(source: ReactNativeOptions['sqlite'], databaseName: string): Promise<SqlDriver> {
  const s = (await source) ?? loadExpoSqlite();
  if (isSqlDriver(s)) return s;
  if (isExpoSqliteDatabase(s)) return expoSqliteDriver(s);
  if (s && typeof (s as ExpoSqliteModuleLike).openDatabaseAsync === 'function') {
    return expoSqliteDriver(await (s as ExpoSqliteModuleLike).openDatabaseAsync(databaseName));
  }
  throw new Error('Argus: no SQLite driver (install expo-sqlite or pass `sqlite`)');
}

/**
 * Initialises the SDK. Call it as early as possible in the JS entry file. Returns synchronously
 * and never throws; the native part (run info, context mirror, crash drain) continues in the
 * background — await `ready()` to observe it.
 *
 * Disabled (no DSN, `enabled: false`) or with consent withheld it installs nothing and opens no
 * storage: the queue is chosen and opened by the first delivery, the JS hooks, AppState listener
 * and native bridge are installed when consent is granted (README, "What the SDK stores on the
 * device"). With consent withheld, native code is told so (that decision is the one thing written).
 */
export function init(options: ReactNativeOptions): ArgusClient {
  teardownCurrent();
  const g = globalThis as unknown as {
    ErrorUtils?: ErrorUtilsLike;
    HermesInternal?: HermesInternalLike;
    __DEV__?: boolean;
    console?: { warn?(message: string): void };
  };
  let client: ArgusClient;
  let clientRef: ArgusClient | undefined;
  const getCurrentClient = (): ArgusClient | undefined => clientRef;
  let ackSpool: AckObservingSpool | undefined;
  let appState: AppStateTracker | undefined;
  let storageError = false;
  let nativeModule: NativeModuleLike | undefined;
  let nativeUsable = false;
  let usesNativeQueue = false;
  let memoryWarnings: AppStateLike | undefined;
  const runtime = options.runtime ?? {};
  const pick = <T>(override: T | null | undefined, fallback: () => T | undefined): T | undefined =>
    override === null ? undefined : (override ?? fallback());
  const hermes = pick(runtime.hermesInternal, () => g.HermesInternal);
  const host: NetworkHost = runtime.networkHost ?? (globalThis as NetworkHost);
  const durableWanted = options.persist !== false && !options.spool;
  const startedAt = Date.now();
  let initMonotonic = 0;

  try {
    const rn = loadReactNative();
    const os = rn?.Platform?.OS;
    const {
      persist: _persist,
      sqlite: _sqlite,
      mmkv: _mmkv,
      databaseName: _databaseName,
      maxSpoolBytes: _maxSpoolBytes,
      persistRecorder: _persistRecorder,
      recorderDatabaseName: _recorderDatabaseName,
      native: _native,
      nativeContextDebounceMs: _debounce,
      updates: _updates,
      collect: _collect,
      networkHosts: _networkHosts,
      ignoreUrls: _ignoreUrls,
      requestIdHeader: _requestIdHeader,
      fatalPersistTimeoutMs: _fatal,
      mobileVitals: _mobileVitals,
      runtime: _runtime,
      ...core
    } = options;
    const opts: ArgusOptions = { sdk: { name: SDK_NAME, version: SDK_VERSION }, ...core };
    if (!opts.platform && (os === 'ios' || os === 'android' || os === 'web')) opts.platform = os as Platform;
    // `stack.format` is NOT forced to `hermes`: core's parser labels a stack `hermes` only when it
    // contains bytecode frames (`address at …`, column = bytecode offset). Dev / source-mode
    // Hermes stacks carry ordinary 1-based line:column positions and must stay `js`.

    // The ORIGINAL fetch, captured before the network collector touches anything; additionally
    // marked so the collector ignores requests the SDK starts itself.
    if (!opts.transport) {
      const original = options.fetch ?? (typeof host.fetch === 'function' ? (host.fetch as FetchLike).bind(globalThis) : undefined);
      if (original) opts.fetch = markOwnRequests(original);
    }

    // Unreadable queue entries are removed so they cannot block the queue: each is an event lost,
    // and the server's coverage only knows what `sdk.health` `dropped` says (`spool_corrupt`).
    // A spool may find them while opening, before the client exists.
    let corruptBeforeClient = 0;
    const onSpoolCorrupt = (n: number): void => {
      const c = getCurrentClient();
      if (c) c.health.drop('spool_corrupt', n);
      else corruptBeforeClient += n;
    };
    const onDegrade = (): void => {
      storageError = true;
      getCurrentClient()?.setCapability('durable_spool', false);
    };
    // A binary built with the Rust core has ONE queue, owned by native code, and crash reports of
    // previous runs may already be in it. It therefore wins over every JS queue option: events put
    // anywhere else would be delivered, but those reports would not.
    //
    // Native code queues crash reports itself (scrubbed by the core, before JS starts) only when
    // nothing in JS has to see them first: with a `beforeSend` hook they keep coming through the
    // drain below, so the hook runs on them exactly as without the core.
    nativeModule = options.native === null ? undefined : (options.native ?? loadNativeModule());
    // The recorder store. Only with native crash capture: a native crash report is the one thing
    // that outlives the JS runtime and needs what the recorder held. It lives in the storage the
    // app gave the SDK for its queue — never in the delivery queue itself, whose records are sent.
    // Opened by its first write, which only an active client makes.
    try {
      nativeUsable = !!nativeModule && typeof nativeModule.install === 'function' && (typeof nativeModule.isAvailable !== 'function' || nativeModule.isAvailable() === true);
    } catch {
      nativeUsable = false;
    }
    const recorderOn = options.recorder?.enabled !== false && options.ringSize !== 0;
    if (!core.recorder?.store && nativeUsable && recorderOn && options.persistRecorder !== false && options.persist !== false && options.collect?.nativeCrashes !== false) {
      if (options.mmkv) {
        const mmkv = options.mmkv;
        const opening = (): Promise<MmkvRecorderStore> =>
          Promise.resolve(mmkv).then((m) => {
            if (!isMmkvLike(m)) throw new Error('Argus: `mmkv` is not a react-native-mmkv instance');
            return new MmkvRecorderStore(m);
          });
        opts.recorder = { ...opts.recorder, store: new LazyRecorderStore('mmkv', opening) };
      } else {
        const source = options.sqlite ?? loadExpoSqlite();
        if (source) {
          // Its own database file when the SDK opens it; the app's connection when it passed one.
          const opening = (): Promise<SqliteRecorderStore> => SqliteRecorderStore.open(resolveDriver(source, options.recorderDatabaseName ?? DEFAULT_RECORDER_DATABASE_NAME));
          opts.recorder = { ...opts.recorder, store: new LazyRecorderStore('sqlite', opening) };
        }
      }
    }
    // With a recorder store the crash reports must come through JavaScript: only here can the
    // pre-crash context be joined to them. Native code then leaves them for the drain, exactly
    // as it does for an app with a `beforeSend` hook.
    const contextInJs = opts.recorder?.store !== undefined;
    // The core scrubs a report it queues before JavaScript with its default rules; an app with its
    // own `scrub` options (extra keys, attribute allowlists) gets them only on the JavaScript path.
    const customScrub = !!options.scrub && Object.keys(options.scrub).length > 0;
    const crashReportsBeforeJs = !options.beforeSend && !contextInJs && !customScrub && options.collect?.nativeCrashes !== false;
    const durable = (): Promise<Spool> =>
      options.mmkv
        ? MmkvSpool.open(options.mmkv, { onCorrupt: onSpoolCorrupt })
        : SqliteSpool.open(resolveDriver(options.sqlite, options.databaseName ?? DEFAULT_DATABASE_NAME), { onCorrupt: onSpoolCorrupt });
    // The database file the SDK creates itself (through the expo-sqlite module, not on a connection
    // the app passed) is deleted when consent is withheld, without being opened (and so created).
    const src = options.sqlite;
    const own: ExpoSqliteModuleLike | undefined =
      options.mmkv || options.persist === false
        ? undefined
        : src === undefined
          ? loadExpoSqlite()
          : typeof (src as ExpoSqliteModuleLike).openDatabaseAsync === 'function' && !isSqlDriver(src) && !isExpoSqliteDatabase(src)
            ? (src as ExpoSqliteModuleLike)
            : undefined;
    const fileName = options.databaseName ?? DEFAULT_DATABASE_NAME;
    // Consent withheld: what the JS queue holds goes, without asking native code for its queue
    // (that starts native capture) — the file, or the records in the app's MMKV / SQLite / spool.
    const discard = async (): Promise<void> => {
      if (typeof own?.deleteDatabaseAsync === 'function') return own.deleteDatabaseAsync(fileName).catch(() => undefined);
      const s = options.spool ?? (!durableWanted ? undefined : options.mmkv ? await MmkvSpool.open(options.mmkv) : options.sqlite ? await SqliteSpool.open(resolveDriver(options.sqlite, fileName)) : undefined);
      await s?.prune({ now: Date.now(), maxBytes: 0, maxEvents: 0 });
    };
    // The queue is chosen by the first spool operation, which only an active client makes: asking
    // native code for its queue starts native capture and records the claim.
    const lazy = (choose: () => Spool | Promise<Spool>): Spool => new FallbackSpool(choose, { onDegrade, discard });
    const m = nativeModule as { isNativeQueueEnabled?: unknown } | undefined;
    let spool: Spool;
    if (typeof m?.isNativeQueueEnabled === 'function') {
      spool = lazy(() => {
        const nativeQueue = nativeQueueOf(nativeModule, { crashReportsBeforeJs });
        if (nativeQueue) {
          usesNativeQueue = true;
          return new NativeQueueSpool(nativeQueue);
        }
        return options.spool ?? (durableWanted ? durable() : new MemorySpool());
      });
    } else if (options.spool) spool = options.spool;
    else if (durableWanted) spool = lazy(durable);
    else spool = new MemorySpool();
    ackSpool = new AckObservingSpool(spool);
    opts.spool = ackSpool;
    opts.delivery = { maxSpoolBytes: options.maxSpoolBytes ?? LIMITS.SPOOL_MAX_BYTES, ...options.delivery };

    const appStateSource = pick(runtime.appState, () => rn?.AppState);
    if (appStateSource && typeof appStateSource.addEventListener === 'function') {
      // Subscribes to AppState only while something listens.
      appState = new AppStateTracker(appStateSource);
      opts.lifecycle ??= appState.lifecycle();
      memoryWarnings = appStateSource;
    }

    const injected = injectedArtifactSetId();
    const early = resolveArtifactSetId({ explicit: options.artifactSetId, injected, updates: options.updates });
    if (early.artifactSetId) opts.artifactSetId = early.artifactSetId;
    else delete opts.artifactSetId;
    const app = resolveAppInfo(options.app, options.updates);
    if (app) opts.app = app;

    const userBeforeSend = options.beforeSend;
    opts.beforeSend = (event: ArgusEvent): ArgusEvent | null => {
      // Values only native knows arrive after `init` returned: stamp them once available.
      const b = current?.client === clientRef ? current?.bridge : undefined;
      if (b) {
        if (!event.process_run_id && b.processRunId) event.process_run_id = b.processRunId;
        if (!event.artifact_set_id && b.artifactSet.artifactSetId) event.artifact_set_id = b.artifactSet.artifactSetId;
        if (!event.platform && (b.platform === 'ios' || b.platform === 'android')) event.platform = b.platform;
      }
      let out: ArgusEvent | null = event;
      if (userBeforeSend) {
        try {
          out = userBeforeSend(event);
        } catch {
          getCurrentClient()?.health.sdkError();
          out = event;
        }
      }
      if (out) b?.observeEvent(out);
      return out;
    };

    client = coreInit(opts);
    clientRef = client;
    if (corruptBeforeClient > 0) client.health.drop('spool_corrupt', corruptBeforeClient);
    initMonotonic = client.clock.monotonic();
  } catch {
    appState?.dispose();
    return coreInit({ ...options, enabled: false });
  }
  const native = nativeUsable ? nativeModule : undefined;
  const cur: Current = { client, bridge: undefined, ready: Promise.resolve(), native };
  current = cur;
  if (!client.enabled) return client;
  // Withheld at init: native code learns it now (persisted for the next launches; it deletes the
  // reports of withheld runs unsent). The decision itself is all that is written.
  if (!client.active && options.consent === 'withheld' && typeof native?.setConsent === 'function') {
    cur.ready = Promise.resolve()
      .then(() => native.setConsent!(false))
      .then(
        () => undefined,
        () => undefined,
      );
  }

  let firstActivation = true;
  client.whenActive(() => {
    const first = firstActivation;
    firstActivation = false;
    const teardown: Unsubscribe[] = [];
    const collect = options.collect ?? {};
    const cap = (name: string, value: boolean | string | number): void => client.setCapability(name, value);
    const safely = <T>(name: string, fallback: T, install: () => T): T => {
      try {
        return install();
      } catch {
        client.health.sdkError();
        cap(name, false);
        return fallback;
      }
    };

    // Whether the queue outlives the process; read again where it matters (it can degrade to memory).
    const durableQueue = (): boolean => (usesNativeQueue || durableWanted ? !storageError : options.spool !== undefined);
    cap('durable_spool', durableQueue());
    // State marks for the flight recorder: held, sent only if an error follows.
    if (memoryWarnings) {
      safely('memory_warnings', undefined, () => {
        // iOS reports memory pressure through AppState; where the platform does not, nothing fires.
        const sub = (memoryWarnings as unknown as { addEventListener(type: string, l: () => void): { remove?(): void } | void }).addEventListener('memoryWarning', () => client.mark('memory.warning', undefined, { level: 'warning' }));
        teardown.push(() => (sub as { remove?: () => void } | undefined)?.remove?.());
      });
    }
    const consoleLevels = options.recorder?.console;
    if (consoleLevels !== undefined && consoleLevels !== false) {
      safely('recorder_console', undefined, () => {
        const target = (globalThis as unknown as { console?: { error?: (...a: unknown[]) => void; warn?: (...a: unknown[]) => void } }).console;
        if (target) teardown.push(client.captureConsole(target, consoleLevels === true ? ['error', 'warn'] : consoleLevels));
        cap('recorder_console', !!target);
      });
    }
    cap('native_queue', usesNativeQueue);
    cap('hermes', !!hermes);

    // Native bridge first: its run info is stamped on everything that follows.
    const b = safely('native_module', undefined, () => {
      const bridge = new NativeBridge(client, {
        module: nativeModule,
        spool: ackSpool!,
        explicitArtifactSetId: options.artifactSetId,
        injectedArtifactSetId: injectedArtifactSetId(),
        updates: options.updates,
        release: options.release,
        environment: options.environment,
        contextDebounceMs: options.nativeContextDebounceMs,
        drainReports: collect.nativeCrashes !== false,
        beforeSend: options.beforeSend,
        // Granted after it was withheld: native code is told before its drain.
        consent: first ? options.consent : 'granted',
      });
      void bridge.start();
      return bridge;
    });
    if (b) {
      cur.bridge = b;
      cur.ready = b.ready;
      teardown.push(() => {
        b.stop();
        if (cur.bridge === b) cur.bridge = undefined;
      });
    }
    // Which bundle runs as expo-updates says: `disabled` (installed, not configured) runs the embedded one.
    cap('updates_launch', updatesLaunch(options.updates));
    if (options.updates?.channel) cap('updates_channel', String(options.updates.channel).slice(0, 64));

    // JS error paths. Health states exactly which hooks exist — never more.
    if (collect.errors === false) cap('js_global_handler', false);
    else {
      const res = safely('js_global_handler', undefined, () => {
        const handlerOpts = { durable: durableQueue, ...(options.fatalPersistTimeoutMs === undefined ? {} : { fatalPersistTimeoutMs: options.fatalPersistTimeoutMs }) };
        return installGlobalErrorHandler(client, pick(runtime.errorUtils, () => g.ErrorUtils), handlerOpts);
      });
      if (res) {
        teardown.push(res.uninstall);
        cap('js_global_handler', res.status === 'installed');
        // A fatal error ends the JS runtime: kept for the next start only by a queue that outlives it;
        // an in-memory one can only try to send it within fatalPersistTimeoutMs (`best_effort`).
        if (res.status === 'installed') cap('fatal_delivery', durableQueue() ? 'next_start' : 'best_effort');
      }
    }
    if (collect.unhandledRejections === false) {
      cap('unhandled_rejections', false);
      cap('rejection_tracker', 'disabled');
    } else {
      const res = safely('unhandled_rejections', undefined, () =>
        installRejectionTracker(client, {
          hermes,
          trackingModule: runtime.rejectionTracking,
          warn: g.__DEV__ === true && typeof g.console?.warn === 'function' ? (msg: string) => g.console!.warn!(msg) : undefined,
        }),
      );
      if (res) {
        teardown.push(res.uninstall);
        // `unavailable` = this runtime exposes no tracker API: rejections are NOT covered.
        cap('unhandled_rejections', res.status !== 'unavailable');
        cap('rejection_tracker', res.status);
      } else cap('rejection_tracker', 'unavailable');
    }

    let networkOwner: NetworkOwner = 'none';
    if (collect.network === false) cap('network', 'disabled');
    else {
      const res = safely('network', undefined, () => {
        const net: NetworkCollectorOptions = {};
        if (options.networkHosts) net.networkHosts = options.networkHosts;
        if (options.ignoreUrls) net.ignoreUrls = options.ignoreUrls;
        if (options.requestIdHeader) net.requestIdHeader = options.requestIdHeader;
        return installNetworkCollector(client, net, host);
      });
      if (res) {
        teardown.push(res.uninstall);
        cap('network', res.owner);
        networkOwner = res.owner;
      }
    }
    // An app sends `traceparent` only to its tracePropagationTargets (it has no origin of its own):
    // `off` tells the server there is no backend trace to join (ADR 0038), not a broken link.
    cap('trace_propagation', networkOwner !== 'none' && (options.tracePropagationTargets?.length ?? 0) > 0 ? 'targets' : 'off');

    if (collect.lifecycle === false) cap('lifecycle', false);
    else {
      cap('lifecycle', !!appState);
      if (appState) teardown.push(appState.emitTo(client));
      // Emitted once the native run id is known (immediately when there is no native module), so
      // the cold start can be tied to its process run; `occurred_at` stays the init time. Once per
      // run: consent granted later is not a second start.
      const coldStart = (): void => void client.emit({ kind: 'lifecycle', name: 'app.cold_start', level: 'info', occurredAtMs: startedAt });
      if (first) {
        if (b?.available) void b.runInfoReady.then(coldStart);
        else coldStart();
      }
    }

    // Read by <ArgusTouchBoundary> only while this client is active.
    if (collect.interactions === false) cap('interactions', false);
    else {
      safely('interactions', undefined, () => {
        teardown.push(
          installInteractionCapture(
            (name, attrs) => client.interaction(name, attrs),
            () => client.health.sdkError(),
            (mounted) => cap('interaction_boundary', mounted),
          ),
        );
        cap('interactions', true);
      });
    }

    // After lifecycle: its listeners are registered, and its first event creates the session.
    const vitals = options.mobileVitals ?? false;
    if (vitals === false) cap('mobile_vitals', false);
    else {
      safely('mobile_vitals', undefined, () => {
        const collector = installMobileVitals(client, vitals === true ? {} : vitals, {
          // The same module object as the crash bridge: its performance functions are optional.
          native: b?.available ? nativeModule : undefined,
          appState,
          initMonotonic,
        });
        teardown.push(() => collector.dispose());
      });
    }
    return () => {
      for (const t of teardown.splice(0).reverse()) {
        try {
          t();
        } catch {
          /* ignore */
        }
      }
    };
  });
  return client;
}

/** Resolves when the native startup sequence (run info, context mirror, crash drain, health) finished. Never rejects. */
export function ready(): Promise<void> {
  return current ? current.ready : Promise.resolve();
}

/** Removes every hook installed by `init` and stops the client. Spooled events stay spooled. */
export function close(): void {
  const c = current;
  teardownCurrent();
  (c?.client ?? getClient())?.close();
}

/**
 * Sets the opaque subject id. The returned promise resolves `true` once the identity change is
 * durable in the native pre-crash context (`false` without the native module).
 */
export function identify(subjectId: string): Promise<boolean> {
  const c = current;
  const client = c?.client ?? getClient();
  if (!client) return Promise.resolve(false);
  client.identify(subjectId);
  if (!c?.bridge || typeof subjectId !== 'string' || !subjectId) return Promise.resolve(false);
  return c.bridge.identified(subjectId);
}

/**
 * Logout. The native identity epoch bump is issued FIRST, then the JS scope is cleared
 * synchronously (so an `identify` of the next user right after `reset()` is never undone).
 * Resolves when the native reset is on disk.
 */
export function reset(): Promise<void> {
  const c = current;
  const client = c?.client ?? getClient();
  const native = c?.bridge ? c.bridge.resetIdentity() : Promise.resolve(false);
  client?.reset();
  return native.then(() => undefined);
}

export interface RnOperationHandle extends OperationHandle {
  /** Resolves `true` when the operation id reached the native pre-crash context (on disk for `critical`). */
  readonly persisted: Promise<boolean>;
}

/**
 * Like core's `startOperation`, and mirrors the operation into the native pre-crash context so a
 * native crash during it can be attributed. `{ critical: true }` makes that write durable before
 * `persisted` resolves — await it before starting work that must not be lost — and marks the
 * operation's events (`attributes.critical`) like core does.
 */
export function startOperation(name: string, attrs?: Record<string, unknown>, opts: { critical?: boolean } = {}): RnOperationHandle {
  const c = current;
  const client = c?.client ?? getClient();
  const noop: OperationHandle = { operation_id: '', name, succeed() {}, fail() {}, cancel() {}, track() {}, captureException: () => undefined };
  // `critical` also travels on the operation's events: the server lists affected critical flows by name.
  const op = client ? client.startOperation(name, attrs, opts.critical === true ? { critical: true } : undefined) : noop;
  const bridge = c?.bridge;
  if (!bridge || !op.operation_id) return { ...op, persisted: Promise.resolve(false) };
  const native = bridge.operationStarted(op.operation_id, opts.critical === true);
  // Critical: the operation's own start event must be in the durable queue too, or a crash right
  // after `await persisted` keeps the operation id but loses the event that says what it was
  // (found by the G6 crash matrix, `op_logout` cell: the spool write had not finished).
  const persisted = opts.critical === true && client ? Promise.all([native, client.settled()]).then(([p]) => p) : native;
  const done = (): void => bridge.operationFinished(op.operation_id);
  return {
    ...op,
    persisted,
    succeed: (a) => (op.succeed(a), done()),
    fail: (code, err, a) => (op.fail(code, err, a), done()),
    cancel: (a) => (op.cancel(a), done()),
  };
}

/**
 * Like core's `withOperation`, on this package's `startOperation`: the run is mirrored into the
 * native pre-crash context while `fn` runs, so a native crash during it is attributed to it. `fn`
 * gets the handle; with `critical: true` it may `await op.persisted` before work that must not be
 * lost (`withOperation` itself never waits). Value, error and timing reach the caller unchanged.
 */
export function withOperation<T>(name: string, fn: (op: RnOperationHandle) => T, options?: WithOperationOptions): T {
  const op = startOperation(name, options?.attributes, options?.critical === true ? { critical: true } : {});
  return runInOperation(op, fn, options);
}

/**
 * The user's telemetry consent. `withheld`: new events are dropped and the queue is cleared
 * (JavaScript), and native crash reports are deleted on the device instead of being sent — now and
 * on later launches, also before JavaScript starts (the decision is persisted natively). A crash
 * report of a run that ended while consent was withheld is never sent, even after consent is
 * granted again. Resolves `true` once native code has the decision on disk (`false` without the
 * native module). Pass the stored decision to `init({ consent })` as well: that is what applies
 * from the very first event of a launch.
 */
export function setConsent(state: 'granted' | 'withheld'): Promise<boolean> {
  const c = current;
  const client = c?.client ?? getClient();
  if (state !== 'granted' && state !== 'withheld') return Promise.resolve(false);
  const before = c?.bridge;
  // Granted: the client installs its hooks and a new bridge, which tells native code before its
  // drain. Withheld: they are removed, bridge included; native code is told directly.
  client?.setConsent(state);
  const bridge = c?.bridge;
  const native = c?.native;
  if (bridge && bridge !== before) return bridge.ready.then(() => typeof native?.setConsent === 'function');
  if (bridge) return bridge.setConsent(state === 'granted');
  if (typeof native?.setConsent !== 'function' || !c?.client.enabled) return Promise.resolve(false);
  return Promise.resolve()
    .then(() => native.setConsent!(state === 'granted'))
    .then(
      () => true,
      () => false,
    );
}

/** Core health plus freshly merged native capture health (`capabilities.native_*`). */
export async function getHealth(): Promise<HealthSnapshot | undefined> {
  const c = current;
  const client = c?.client ?? getClient();
  if (!client) return undefined;
  await c?.bridge?.refreshHealth();
  return client.getHealth();
}

/**
 * The SDK's own diagnosis (see `@getargus/core` getDiagnostics), after refreshing the native
 * module's health: whether the native module is in the binary, whether native crash capture
 * is installed, which queue is used and whether it is durable, plus the identity native code
 * resolved (artifact set, platform). No network, no event content.
 */
export async function getDiagnostics(): Promise<SdkDiagnostics> {
  const c = current;
  const client = c?.client ?? getClient();
  await c?.bridge?.refreshHealth();
  const input = await diagnosticInput(client);
  const b = c?.bridge;
  if (b) {
    if (!input.artifact_set_id && b.artifactSet.artifactSetId) input.artifact_set_id = b.artifactSet.artifactSetId;
    if (!input.platform && (b.platform === 'ios' || b.platform === 'android')) input.platform = b.platform;
  }
  return diagnose(input);
}

export { SqliteSpool, expoSqliteDriver } from './sqlite-spool';
export { SqliteRecorderStore, MmkvRecorderStore, LazyRecorderStore, DEFAULT_RECORDER_DATABASE_NAME, DEFAULT_MMKV_RECORDER_PREFIX } from './recorder-store';
export { MmkvSpool, isMmkvLike, DEFAULT_MMKV_PREFIX } from './mmkv-spool';
export type { MmkvLike, MmkvSpoolOptions } from './mmkv-spool';
export type { SqlDriver, SqlRow, SqlValue, ExpoSqliteDatabaseLike, ExpoSqliteModuleLike, SqliteSpoolOptions } from './sqlite-spool';
export { installGlobalErrorHandler, installRejectionTracker } from './errors';
export type {
  ErrorUtilsLike,
  GlobalErrorHandler,
  GlobalHandlerOptions,
  HermesInternalLike,
  RejectionTrackerOptions,
  RejectionTrackerStatus,
  RejectionTrackingModuleLike,
} from './errors';
export { installNetworkCollector, markOwnRequests } from './network';
export type { NetworkCollectorOptions, NetworkHost, NetworkOwner } from './network';
export { createNavigationTracker, trackRoute, focusedRoute, markNavigationStart, markFirstScreenReady } from './navigation';
export {
  installMobileVitals,
  getMobileVitals,
  rateMobileVital,
  MobileVitals,
  MOBILE_VITAL_THRESHOLDS,
  STALL_THRESHOLD_MS,
  SEVERE_STALL_MS,
  APP_START_EVENT,
  SCREEN_VITALS_EVENT,
} from './vitals';
export type {
  MobileVitalsOptions,
  MobileVitalsDeps,
  MobileVitalName,
  MobileVitalRating,
  NativePerformanceLike,
  NativeAppStartTiming,
  NativePerformanceSample,
} from './vitals';
export type { NavigationTracker, NavigationTrackerOptions, NavigationRefLike, NavigationStateLike, RouteLike } from './navigation';
export { AppStateTracker } from './lifecycle';
export type { AppStateLike } from './lifecycle';
export { NativeBridge, AckObservingSpool, toCrashEvent } from './native';
export type { NativeModuleLike, NativeRunInfo, NativeContextPatch, NativeCaptureHealth, NativeDrainedReport } from './native';
export { resolveArtifactSetId, resolveAppInfo, injectedArtifactSetId, isOtaLaunch, updatesLaunch, ARTIFACT_SET_GLOBAL } from './identity';
export type { UpdatesInfoLike, UpdatesLaunch, ArtifactSetResolution, ArtifactSetSource } from './identity';
export { ArgusErrorBoundary } from './error-boundary';
export { ArgusTouchBoundary, ArgusIgnore, describeTouch } from './interactions';
export type { ArgusTouchBoundaryProps } from './interactions';
export type { ArgusErrorBoundaryProps } from './error-boundary';
export {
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
  flush,
  getClient,
  emit,
  linkErrorToResponse,
  FallbackSpool,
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
  RecorderStore,
  RecorderSummary,
  FlagSource,
  FlagVariant,
  Flags,
} from '@getargus/core';
