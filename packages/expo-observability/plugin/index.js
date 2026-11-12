// Expo config plugin for @argus-sdk/expo.
//
// Autolinking already wires everything that needs code (the iOS ExpoAppDelegateSubscriber and the
// Android ApplicationLifecycleListener come from expo-module.config.json / the *Package.kt file).
// What autolinking cannot do is give native code its build identity BEFORE JavaScript runs, so a
// crash that happens before the JS bundle loads can still be symbolicated against the exact build.
// This plugin writes that identity into Info.plist and AndroidManifest meta-data:
//
//   Info.plist            ArgusArtifactSetId, ArgusRelease, ArgusNativeCaptureEnabled, ArgusMaxCrashReports
//   AndroidManifest.xml   dev.argus.ARTIFACT_SET_ID, dev.argus.RELEASE, dev.argus.NATIVE_CAPTURE_ENABLED
//
// It is DSN-independent on purpose: no ingest key, endpoint or tenant is ever written to native config.
//
// Plain CommonJS (no build step) so `expo prebuild` can load it straight from the package.

const PLIST = {
  artifactSetId: 'ArgusArtifactSetId',
  release: 'ArgusRelease',
  enabled: 'ArgusNativeCaptureEnabled',
  maxCrashReports: 'ArgusMaxCrashReports',
};

const META = {
  artifactSetId: 'dev.argus.ARTIFACT_SET_ID',
  release: 'dev.argus.RELEASE',
  enabled: 'dev.argus.NATIVE_CAPTURE_ENABLED',
};

// aapt coerces meta-data values that look numeric ("1.10" → 1.1, "0123" → 123). Prefixing keeps
// them strings; android/…/ArgusCapture.kt strips the prefix.
const ANDROID_STRING_PREFIX = 'argus:';

// artifacts-v1.md §1: ≤ 128 chars, [A-Za-z0-9._:-]
const ARTIFACT_SET_ID_PATTERN = /^[A-Za-z0-9._:-]{1,128}$/;

/**
 * @typedef {object} ArgusPluginProps
 * @property {string} [artifactSetId] Exact build artifact identity for both platforms.
 * @property {string} [release] Human-readable release, e.g. "app@1.2.0+34". Native derives one when omitted.
 * @property {boolean} [enabled] Set false to ship the module with native capture switched off. Default true.
 * @property {{ artifactSetId?: string, maxCrashReports?: number }} [ios]
 * @property {{ artifactSetId?: string }} [android]
 */

/**
 * Resolves props + environment for one platform. Environment wins so CI can inject the id that
 * `argus artifacts new-id` generated for this very build:
 *   ARGUS_ARTIFACT_SET_ID_IOS / ARGUS_ARTIFACT_SET_ID_ANDROID, then ARGUS_ARTIFACT_SET_ID, ARGUS_RELEASE.
 * @param {ArgusPluginProps | void} props
 * @param {'ios' | 'android'} platform
 * @param {Record<string, string | undefined>} env
 */
function resolveProps(props, platform, env) {
  const p = props || {};
  const platformProps = p[platform] || {};
  const artifactSetId =
    env[`ARGUS_ARTIFACT_SET_ID_${platform.toUpperCase()}`] ||
    env.ARGUS_ARTIFACT_SET_ID ||
    platformProps.artifactSetId ||
    p.artifactSetId ||
    '';
  if (artifactSetId && !ARTIFACT_SET_ID_PATTERN.test(artifactSetId)) {
    throw new Error(
      `@argus-sdk/expo: invalid artifactSetId "${artifactSetId}" for ${platform}: ` +
        'expected 1-128 characters of [A-Za-z0-9._:-] (docs/protocol/artifacts-v1.md).'
    );
  }
  const release = env.ARGUS_RELEASE || p.release || '';
  if (release.length > 200) {
    throw new Error('@argus-sdk/expo: release must be at most 200 characters.');
  }
  let maxCrashReports;
  if (platform === 'ios' && platformProps.maxCrashReports != null) {
    maxCrashReports = Number(platformProps.maxCrashReports);
    if (!Number.isInteger(maxCrashReports) || maxCrashReports < 1 || maxCrashReports > 50) {
      throw new Error('@argus-sdk/expo: ios.maxCrashReports must be an integer between 1 and 50.');
    }
  }
  return { artifactSetId, release, enabled: p.enabled !== false, maxCrashReports };
}

/** Pure: returns the Info.plist dictionary with the Argus keys applied (stale keys removed). */
function applyInfoPlist(infoPlist, resolved) {
  const out = { ...infoPlist };
  for (const key of Object.values(PLIST)) delete out[key];
  if (resolved.artifactSetId) out[PLIST.artifactSetId] = resolved.artifactSetId;
  if (resolved.release) out[PLIST.release] = resolved.release;
  if (!resolved.enabled) out[PLIST.enabled] = false;
  if (resolved.maxCrashReports != null) out[PLIST.maxCrashReports] = resolved.maxCrashReports;
  return out;
}

/** Pure: mutates and returns the <application> node of a parsed AndroidManifest. */
function applyAndroidApplication(application, resolved) {
  const names = new Set(Object.values(META));
  const existing = Array.isArray(application['meta-data']) ? application['meta-data'] : [];
  const metaData = existing.filter((item) => !(item && item.$ && names.has(item.$['android:name'])));
  const add = (name, value) => metaData.push({ $: { 'android:name': name, 'android:value': value } });
  if (resolved.artifactSetId) add(META.artifactSetId, ANDROID_STRING_PREFIX + resolved.artifactSetId);
  if (resolved.release) add(META.release, ANDROID_STRING_PREFIX + resolved.release);
  if (!resolved.enabled) add(META.enabled, 'false');
  if (metaData.length > 0) application['meta-data'] = metaData;
  else delete application['meta-data'];
  return application;
}

let warned = false;
function warnMissingArtifactSetId(platform) {
  if (warned) return;
  warned = true;
  // eslint-disable-next-line no-console
  console.warn(
    `[@argus-sdk/expo] No artifactSetId for ${platform}. Native crash capture still works, but crashes ` +
      'that happen before JavaScript starts cannot be tied to an exact artifact set. ' +
      'Pass { artifactSetId } to the plugin or set ARGUS_ARTIFACT_SET_ID at prebuild time.'
  );
}

/** @type {import('expo/config-plugins').ConfigPlugin<ArgusPluginProps | void>} */
const withArgusObservability = (config, props) => {
  // Required lazily so the pure helpers above can be tested without Expo installed.
  const { withInfoPlist, withAndroidManifest, AndroidConfig } = require('expo/config-plugins');

  config = withInfoPlist(config, (mod) => {
    const resolved = resolveProps(props, 'ios', process.env);
    if (!resolved.artifactSetId && resolved.enabled) warnMissingArtifactSetId('ios');
    mod.modResults = applyInfoPlist(mod.modResults, resolved);
    return mod;
  });

  config = withAndroidManifest(config, (mod) => {
    const resolved = resolveProps(props, 'android', process.env);
    if (!resolved.artifactSetId && resolved.enabled) warnMissingArtifactSetId('android');
    const application = AndroidConfig.Manifest.getMainApplicationOrThrow(mod.modResults);
    applyAndroidApplication(application, resolved);
    return mod;
  });

  return config;
};

module.exports = withArgusObservability;
module.exports.default = withArgusObservability;
module.exports.resolveProps = resolveProps;
module.exports.applyInfoPlist = applyInfoPlist;
module.exports.applyAndroidApplication = applyAndroidApplication;
module.exports.PLIST = PLIST;
module.exports.META = META;
module.exports.ANDROID_STRING_PREFIX = ANDROID_STRING_PREFIX;
