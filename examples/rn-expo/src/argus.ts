import * as Application from 'expo-application';
import * as Updates from 'expo-updates';
import { init } from '@getargus/react-native';

// EXPO_PUBLIC_* variables are inlined by Expo at bundle time. The DSN (ingest key) is public by
// design; upload keys never belong in the app.
const dsn = process.env.EXPO_PUBLIC_ARGUS_DSN;
const version = Application.nativeApplicationVersion ?? undefined;
const build = Application.nativeBuildVersion ?? undefined;

// The crash matrix can be run without the hook below (EXPO_PUBLIC_ARGUS_BEFORE_SEND=0). It matters
// with the Rust core (`rustCore: true` in the config plugin): an app WITHOUT a beforeSend hook
// lets native code scrub and queue crash reports itself, before JavaScript starts; with a hook
// they keep coming through JavaScript so the hook sees them.
const withBeforeSend = process.env.EXPO_PUBLIC_ARGUS_BEFORE_SEND !== '0';

// Native crash reports drained on the next launch come through here too (kind "crash"), which
// is where app-specific scrubbing of a native message belongs. The example only leaves a mark.
const beforeSend: NonNullable<Parameters<typeof init>[0]['beforeSend']> = (event) => {
  if (event.kind === 'crash') event.attributes = { ...event.attributes, example_before_send: true };
  return event;
};

export const argus = init({
  dsn,
  // Human context. The exact bundle is identified by the artifact set id, which is resolved
  // automatically: explicit option → id compiled into this bundle by metro.config.js → native build.
  release: version && build ? `argus-rn-example@${version}+${build}` : undefined,
  environment: __DEV__ ? 'development' : 'production',
  app: { version, build },
  // runtime_version / update_id / is_embedded, and "is an OTA update running?".
  updates: Updates,
  // Origins that receive `traceparent` and whose host + normalised route are recorded.
  tracePropagationTargets: process.env.EXPO_PUBLIC_API_ORIGIN ? [process.env.EXPO_PUBLIC_API_ORIGIN] : [],
  ...(withBeforeSend ? { beforeSend } : {}),
  // Test knob for the "queue under pressure" scenario; unset = the SDK default (10 MiB).
  ...(process.env.EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES ? { maxSpoolBytes: Number(process.env.EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES) } : {}),
});

if (!argus.enabled) console.warn('Argus is disabled: set EXPO_PUBLIC_ARGUS_DSN before bundling.');
