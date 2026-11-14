import * as Application from 'expo-application';
import * as Updates from 'expo-updates';
import { init, type ReactNativeOptions } from '@getargus/react-native';
import { CrashLab } from './crash-lab';

// EXPO_PUBLIC_* variables are inlined by Expo at bundle time. The DSN (ingest key) is public by
// design; upload keys never belong in the app.
const version = Application.nativeApplicationVersion ?? undefined;
const build = Application.nativeBuildVersion ?? undefined;

/**
 * Test-only launch configuration of the crash matrix (scripts/crash-matrix/matrix.json): the
 * driver passes `ARGUS_CONFIG=key=value,…` with EVERY launch (launch environment on iOS, intent
 * extra on Android), so one Release build serves several cells of the matrix. Unset in normal use.
 *   dsn=<ingest DSN>            a project of its own per matrix configuration
 *   env=<environment>
 *   storage=sqlite|mmkv          the JS queue (ignored when the binary has the Rust core: one queue)
 *   hook=1|0|drop                the app's beforeSend: marks crash events / absent / drops crash events
 *   consent=granted|withheld     passed to init({ consent })
 *   recorder=0                   no flight-recorder store: with the Rust core and no hook, native code
 *                                then queues crash reports itself before JavaScript (ADR 0009)
 *   fault=full|sqlite_full|mmkv_full  deterministic "disk full" for the JS queue (see below)
 *   api=<origin>                 the full-stack matrix's tRPC backend (src/fullstack.ts); also a
 *                                trace propagation target. Further keys of that matrix: tag, user,
 *                                what, mode, kind, … (read by src/fullstack.ts only)
 */
export const launchConfig: Record<string, string> = Object.fromEntries(
  (CrashLab?.config?.() ?? '')
    .split(',')
    .map((pair) => pair.split('='))
    .filter((kv) => kv.length === 2 && kv[0])
    .map(([k, v]) => [k!.trim(), v!.trim()]),
);

const dsn = launchConfig.dsn || process.env.EXPO_PUBLIC_ARGUS_DSN;

// The crash matrix can be run without the hook below (EXPO_PUBLIC_ARGUS_BEFORE_SEND=0, or hook=0 in
// the launch configuration). It matters with the Rust core (`rustCore: true` in the config plugin):
// an app WITHOUT a beforeSend hook lets native code scrub and queue crash reports itself, before
// JavaScript starts; with a hook they keep coming through JavaScript so the hook sees them.
const hook = launchConfig.hook ?? (process.env.EXPO_PUBLIC_ARGUS_BEFORE_SEND === '0' ? '0' : '1');

// Native crash reports drained on the next launch come through here too (kind "crash"), which
// is where app-specific scrubbing of a native message belongs. The example only leaves a mark.
type BeforeSend = NonNullable<ReactNativeOptions['beforeSend']>;
const beforeSend: BeforeSend = (event) => {
  if (event.kind === 'crash') event.attributes = { ...event.attributes, example_before_send: true };
  return event;
};
const dropCrashes: BeforeSend = (event) => (event.kind === 'crash' ? null : event);

/**
 * "Disk full" for the JS queue, deterministically and through the storage's own error path:
 * SQLite: the queue's connection gets `PRAGMA max_page_count`, so a write that would grow the file
 * fails with SQLITE_FULL ("database or disk is full") exactly as on a full disk. MMKV: the instance
 * throws on `set` once it holds a few kilobytes (MMKV itself cannot be made to fail like that).
 */
function storage(): Pick<ReactNativeOptions, 'sqlite' | 'mmkv'> {
  // `full`: the fault of the configured storage.
  const fault = launchConfig.fault === 'full' ? (launchConfig.storage === 'mmkv' ? 'mmkv_full' : 'sqlite_full') : launchConfig.fault;
  if (launchConfig.storage === 'mmkv') {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const { createMMKV } = require('react-native-mmkv') as typeof import('react-native-mmkv');
    const real = createMMKV({ id: 'argus-spool' });
    if (fault !== 'mmkv_full') return { mmkv: real };
    let bytes = 0;
    return {
      mmkv: {
        set(key: string, value: string) {
          bytes += key.length + value.length;
          if (bytes > 4096) throw new Error('No space left on device (crash-lab mmkv_full)');
          real.set(key, value);
        },
        getString: (key: string) => real.getString(key),
        getAllKeys: () => real.getAllKeys(),
        remove: (key: string) => real.remove(key),
      },
    };
  }
  if (fault === 'sqlite_full') {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const SQLite = require('expo-sqlite') as typeof import('expo-sqlite');
    return {
      // A database of its own: an older queue file has free pages that new rows would reuse
      // without the file growing, so the limit would never be reached.
      sqlite: SQLite.openDatabaseAsync('argus-spool-full.db').then(async (db) => {
        await db.execAsync('PRAGMA journal_mode = DELETE');
        await db.execAsync('VACUUM');
        const [{ page_count: pages }] = (await db.getAllAsync('PRAGMA page_count')) as { page_count: number }[];
        // Room for the table and its index, nothing for events: the first write fails with SQLITE_FULL.
        await db.getAllAsync(`PRAGMA max_page_count = ${Math.max(Number(pages) || 0, 1) + 3}`);
        return db;
      }),
    };
  }
  return {};
}

export const argus = init({
  dsn,
  // Human context. The exact bundle is identified by the artifact set id, which is resolved
  // automatically: explicit option → id compiled into this bundle by metro.config.js → native build.
  release: version && build ? `argus-rn-example@${version}+${build}` : undefined,
  environment: launchConfig.env || (__DEV__ ? 'development' : 'production'),
  app: { version, build },
  // runtime_version / update_id / is_embedded, and "is an OTA update running?".
  updates: Updates,
  // Origins that receive `traceparent` and whose host + normalised route are recorded.
  // (`api=` in the launch configuration: the full-stack matrix's backend, scripts/fullstack-matrix.)
  tracePropagationTargets: [launchConfig.api, process.env.EXPO_PUBLIC_API_ORIGIN].filter((o): o is string => Boolean(o)),
  ...(hook === '1' ? { beforeSend } : hook === 'drop' ? { beforeSend: dropCrashes } : {}),
  ...(launchConfig.consent === 'withheld' || launchConfig.consent === 'granted' ? { consent: launchConfig.consent } : {}),
  ...storage(),
  ...(launchConfig.recorder === '0' ? { persistRecorder: false } : {}),
  // Test knob for the "queue under pressure" scenario; unset = the SDK default (10 MiB).
  ...(process.env.EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES ? { maxSpoolBytes: Number(process.env.EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES) } : {}),
});

if (!argus.enabled) console.warn('Argus is disabled: set EXPO_PUBLIC_ARGUS_DSN before bundling.');
