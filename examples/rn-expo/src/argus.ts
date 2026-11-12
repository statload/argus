import * as Application from 'expo-application';
import * as Updates from 'expo-updates';
import { init } from '@argus-sdk/react-native';

// EXPO_PUBLIC_* variables are inlined by Expo at bundle time. The DSN (ingest key) is public by
// design; upload keys never belong in the app.
const dsn = process.env.EXPO_PUBLIC_ARGUS_DSN;
const version = Application.nativeApplicationVersion ?? undefined;
const build = Application.nativeBuildVersion ?? undefined;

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
});

if (!argus.enabled) console.warn('Argus is disabled: set EXPO_PUBLIC_ARGUS_DSN before bundling.');
