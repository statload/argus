// Expo config plugin for @getargus/expo.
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
// `rustCore: true` (opt-in, docs/adr/0009-mobile-rust-core.md) additionally links the prebuilt Rust
// mobile core and makes native code own the event queue:
//
//   Info.plist / manifest     ArgusRustCoreEnabled, ArgusEnvironment / dev.argus.RUST_CORE_ENABLED, dev.argus.ENVIRONMENT
//   Podfile.properties.json   "argus.rustCore": "true"   → the podspec vendors ArgusCore.xcframework
//   gradle.properties         argus.rustCore=true        → Gradle packages libargus_core.so
//
// `uploadSymbols` (default true) makes every Release build upload its own symbols, keyed by the
// identity the app reports (packages/build-tools/src/mobile.ts):
//
//   iOS       "Bundle React Native code and images" writes the Hermes-composed map (SOURCEMAP_FILE);
//             a last run-script phase "Argus: build identity and symbols" gives the build a NEW
//             artifact set id in the built Info.plist and uploads dSYMs + map (`argus-build xcode`)
//   Android   app/build.gradle applies @getargus/expo/android/argus.gradle: a per-build id merged
//             into the manifest (placeholder ${argusArtifactSetId}) and argusUpload<Variant> before
//             assemble/bundle of every release variant (`argus-build gradle`)
//
// `uploadSymbols: 'required'` fails the build when symbols cannot be uploaded (missing ARGUS_URL /
// ARGUS_UPLOAD_KEY, server error); the default warns once. Env ARGUS_SYMBOL_UPLOAD wins.
//
// It is DSN-independent on purpose: no ingest key, endpoint or tenant is ever written to native config,
// and upload credentials are read from the build environment only.
//
// Plain CommonJS (no build step) so `expo prebuild` can load it straight from the package.

const PLIST = {
  artifactSetId: 'ArgusArtifactSetId',
  release: 'ArgusRelease',
  enabled: 'ArgusNativeCaptureEnabled',
  maxCrashReports: 'ArgusMaxCrashReports',
  rustCore: 'ArgusRustCoreEnabled',
  environment: 'ArgusEnvironment',
};

const META = {
  artifactSetId: 'dev.argus.ARTIFACT_SET_ID',
  release: 'dev.argus.RELEASE',
  enabled: 'dev.argus.NATIVE_CAPTURE_ENABLED',
  rustCore: 'dev.argus.RUST_CORE_ENABLED',
  environment: 'dev.argus.ENVIRONMENT',
};

// Build-time switch read by ArgusObservability.podspec and android/build.gradle.
const BUILD_PROPERTY = 'argus.rustCore';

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
 * @property {boolean} [rustCore] Link the Rust mobile core and let native code own the event queue. Default false.
 * @property {string} [environment] Environment of crash reports native code queues itself (only read with `rustCore`).
 * @property {boolean | 'required'} [uploadSymbols] Release builds upload dSYM / R8 mapping / .so / Hermes map. Default true.
 * @property {{ artifactSetId?: string, maxCrashReports?: number }} [ios]
 * @property {{ artifactSetId?: string }} [android]
 */

/**
 * Resolves props + environment for one platform. Environment wins so CI can inject the id that
 * `argus artifacts new-id` generated for this very build:
 *   ARGUS_ARTIFACT_SET_ID_IOS / ARGUS_ARTIFACT_SET_ID_ANDROID, then ARGUS_ARTIFACT_SET_ID, ARGUS_RELEASE,
 *   ARGUS_RUST_CORE (1 | true | 0 | false), ARGUS_ENVIRONMENT.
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
      `@getargus/expo: invalid artifactSetId "${artifactSetId}" for ${platform}: ` +
        'expected 1-128 characters of [A-Za-z0-9._:-] (docs/protocol/artifacts-v1.md).'
    );
  }
  const release = env.ARGUS_RELEASE || p.release || '';
  if (release.length > 200) {
    throw new Error('@getargus/expo: release must be at most 200 characters.');
  }
  let maxCrashReports;
  if (platform === 'ios' && platformProps.maxCrashReports != null) {
    maxCrashReports = Number(platformProps.maxCrashReports);
    if (!Number.isInteger(maxCrashReports) || maxCrashReports < 1 || maxCrashReports > 50) {
      throw new Error('@getargus/expo: ios.maxCrashReports must be an integer between 1 and 50.');
    }
  }
  const flag = env.ARGUS_RUST_CORE;
  const rustCore = flag === '1' || flag === 'true' ? true : flag === '0' || flag === 'false' ? false : p.rustCore === true;
  const environment = env.ARGUS_ENVIRONMENT || p.environment || '';
  if (typeof environment !== 'string' || environment.length > 64) {
    throw new Error('@getargus/expo: environment must be a string of at most 64 characters.');
  }
  const us = p.uploadSymbols;
  if (us !== undefined && us !== true && us !== false && us !== 'required') {
    throw new Error("@getargus/expo: uploadSymbols must be true, false or 'required'.");
  }
  const uploadSymbols = us === false ? 'off' : us === 'required' ? 'required' : 'auto';
  return { artifactSetId, release, enabled: p.enabled !== false, maxCrashReports, rustCore, environment, uploadSymbols };
}

const MARK = '@getargus/expo';
const PHASE_NAME = 'Argus: build identity and symbols';
const SOURCEMAP_LINE = 'export SOURCEMAP_FILE="${SOURCEMAP_FILE:-$DERIVED_FILE_DIR/main.jsbundle.map}" # ' + MARK;

const symbolsOn = (resolved) => resolved.enabled && resolved.uploadSymbols !== 'off';

/** The script of the Argus phase (ios/<app>.xcodeproj). */
function phaseScript(policy) {
  return [
    `# ${MARK}: gives this Release build its artifact set id (built Info.plist) and uploads its dSYMs and`,
    '# Hermes source map to Argus. Credentials: ARGUS_URL / ARGUS_UPLOAD_KEY from the build environment.',
    'if [[ -f "$PODS_ROOT/../.xcode.env" ]]; then source "$PODS_ROOT/../.xcode.env"; fi',
    'if [[ -f "$PODS_ROOT/../.xcode.env.local" ]]; then source "$PODS_ROOT/../.xcode.env.local"; fi',
    SOURCEMAP_LINE,
    `export ARGUS_SYMBOL_UPLOAD="\${ARGUS_SYMBOL_UPLOAD:-${policy}}"`,
    // dsymutil may still be writing the dSYM when the phase starts; wait for it (bounded).
    'if [[ "$DEBUG_INFORMATION_FORMAT" == "dwarf-with-dsym" && "$CONFIGURATION" != *Debug* ]]; then',
    '  for i in $(seq 1 120); do [[ -f "$DWARF_DSYM_FOLDER_PATH/$DWARF_DSYM_FILE_NAME/Contents/Resources/DWARF/$EXECUTABLE_NAME" ]] && break; sleep 0.5; done',
    'fi',
    `"$NODE_BINARY" "$("$NODE_BINARY" --print "require.resolve('@getargus/expo/scripts/build-hook.js')")" xcode`,
    '',
  ].join('\n');
}

const withoutOurLines = (script) => script.split('\n').filter((l) => !l.includes(`# ${MARK}`)).join('\n');

/** Pure: the bundle phase script with SOURCEMAP_FILE exported (idempotent). */
function applyBundlePhaseScript(script) {
  if (script.includes(SOURCEMAP_LINE)) return script;
  const lines = withoutOurLines(script).split('\n');
  // Before the line that runs react-native-xcode.sh (the last command of the phase).
  let at = lines.findIndex((l) => l.includes('react-native-xcode.sh'));
  if (at === -1) at = lines.length;
  lines.splice(at, 0, SOURCEMAP_LINE);
  return lines.join('\n');
}

const unquote = (s) => (typeof s === 'string' && s.startsWith('"') ? JSON.parse(s) : s);
const quote = (s) => JSON.stringify(s);

/** Mutates an `xcode` project: SOURCEMAP_FILE in the bundle phase, the Argus phase last. Exported for tests. */
function applyXcodeProject(project, resolved) {
  const objects = project.hash.project.objects;
  const phases = objects.PBXShellScriptBuildPhase || {};
  let bundleFound = false;
  for (const key of Object.keys(phases)) {
    const phase = phases[key];
    if (key.endsWith('_comment') || !phase || typeof phase !== 'object') continue;
    const name = unquote(phase.name) || '';
    if (name === PHASE_NAME) {
      // Removed and re-added, so a changed policy / script applies and the phase stays last.
      removePhase(objects, key);
      continue;
    }
    if (name.includes('Bundle React Native code and images')) {
      bundleFound = true;
      const script = unquote(phase.shellScript) || '';
      phase.shellScript = quote(symbolsOn(resolved) ? applyBundlePhaseScript(script) : withoutOurLines(script));
    }
  }
  if (!symbolsOn(resolved)) return { bundleFound };
  const target = project.getFirstTarget().uuid;
  const added = project.addBuildPhase([], 'PBXShellScriptBuildPhase', PHASE_NAME, target, {
    shellPath: '/bin/sh',
    // The `xcode` package escapes quotes only; newlines are written escaped like Xcode's own phases.
    shellScript: phaseScript(resolved.uploadSymbols).replace(/\n/g, '\\n'),
    inputPaths: [quote('$(TARGET_BUILD_DIR)/$(INFOPLIST_PATH)')],
  });
  // Runs on every build on purpose (every build gets its own id): "Based on dependency analysis" off.
  if (added && added.buildPhase) added.buildPhase.alwaysOutOfDate = 1;
  return { bundleFound };
}

function removePhase(objects, key) {
  delete objects.PBXShellScriptBuildPhase[key];
  delete objects.PBXShellScriptBuildPhase[`${key}_comment`];
  for (const k of Object.keys(objects.PBXNativeTarget || {})) {
    const t = objects.PBXNativeTarget[k];
    if (k.endsWith('_comment') || !t || !Array.isArray(t.buildPhases)) continue;
    t.buildPhases = t.buildPhases.filter((p) => p.value !== key);
  }
}

const GRADLE_BEGIN = `// ${MARK}: build identity and symbol upload (begin)`;
const GRADLE_END = `// ${MARK}: (end)`;
const GRADLE_APPLY = `apply from: new File(["node", "--print", "require.resolve('@getargus/expo/android/argus.gradle')"].execute(null, rootDir).text.trim())`;

/** Pure: app/build.gradle with the argus.gradle apply block added or removed (idempotent). */
function applyAppBuildGradle(contents, resolved) {
  const start = contents.indexOf(GRADLE_BEGIN);
  const end = contents.indexOf(GRADLE_END);
  let out = contents;
  if (start !== -1 && end > start) out = contents.slice(0, start).replace(/\n+$/, '\n') + contents.slice(end + GRADLE_END.length).replace(/^\n+/, '');
  if (!symbolsOn(resolved)) return out;
  return `${out.replace(/\n*$/, '\n')}\n${GRADLE_BEGIN}\n${GRADLE_APPLY}\n${GRADLE_END}\n`;
}

/**
 * The prebuilt core must be in the package when an app asks for it. It always is in a published
 * package; a source checkout builds it with scripts/mobile-core-build.sh.
 */
function assertNativeCorePresent(packageRoot) {
  const fs = require('node:fs');
  const path = require('node:path');
  if (!fs.existsSync(path.join(packageRoot, 'native-core', 'manifest.json'))) {
    throw new Error(
      '@getargus/expo: rustCore is enabled but the prebuilt Rust core (native-core/) is missing from the package. ' +
        'In a source checkout, build it with scripts/mobile-core-build.sh.'
    );
  }
}

/** Pure: Podfile.properties.json with the build-time switch applied. */
function applyPodfileProperties(properties, resolved) {
  const out = { ...properties };
  delete out[BUILD_PROPERTY];
  if (resolved.rustCore && resolved.enabled) out[BUILD_PROPERTY] = 'true';
  return out;
}

const GRADLE_ID_PROPERTY = 'argus.artifactSetId';
const GRADLE_POLICY_PROPERTY = 'argus.symbolUpload';

/** Pure: gradle.properties entries (expo's `{type, key, value}` list) with the build-time switches applied. */
function applyGradleProperties(properties, resolved) {
  const ours = new Set([BUILD_PROPERTY, GRADLE_ID_PROPERTY, GRADLE_POLICY_PROPERTY]);
  const out = properties.filter((item) => !(item.type === 'property' && ours.has(item.key)));
  if (resolved.rustCore && resolved.enabled) out.push({ type: 'property', key: BUILD_PROPERTY, value: 'true' });
  if (resolved.uploadSymbols && symbolsOn(resolved)) {
    out.push({ type: 'property', key: GRADLE_POLICY_PROPERTY, value: resolved.uploadSymbols });
    if (resolved.artifactSetId) out.push({ type: 'property', key: GRADLE_ID_PROPERTY, value: resolved.artifactSetId });
  }
  return out;
}

/** Pure: returns the Info.plist dictionary with the Argus keys applied (stale keys removed). */
function applyInfoPlist(infoPlist, resolved) {
  const out = { ...infoPlist };
  for (const key of Object.values(PLIST)) delete out[key];
  if (resolved.artifactSetId) out[PLIST.artifactSetId] = resolved.artifactSetId;
  if (resolved.release) out[PLIST.release] = resolved.release;
  if (!resolved.enabled) out[PLIST.enabled] = false;
  if (resolved.maxCrashReports != null) out[PLIST.maxCrashReports] = resolved.maxCrashReports;
  if (resolved.rustCore && resolved.enabled) {
    out[PLIST.rustCore] = true;
    if (resolved.environment) out[PLIST.environment] = resolved.environment;
  }
  return out;
}

/** Pure: mutates and returns the <application> node of a parsed AndroidManifest. */
function applyAndroidApplication(application, resolved) {
  const names = new Set(Object.values(META));
  const existing = Array.isArray(application['meta-data']) ? application['meta-data'] : [];
  const metaData = existing.filter((item) => !(item && item.$ && names.has(item.$['android:name'])));
  const add = (name, value) => metaData.push({ $: { 'android:name': name, 'android:value': value } });
  // With symbol upload the id is per build: Gradle merges it in (android/argus.gradle).
  if (resolved.uploadSymbols && symbolsOn(resolved)) add(META.artifactSetId, ANDROID_STRING_PREFIX + '${argusArtifactSetId}');
  else if (resolved.artifactSetId) add(META.artifactSetId, ANDROID_STRING_PREFIX + resolved.artifactSetId);
  if (resolved.release) add(META.release, ANDROID_STRING_PREFIX + resolved.release);
  if (!resolved.enabled) add(META.enabled, 'false');
  if (resolved.rustCore && resolved.enabled) {
    add(META.rustCore, 'true');
    if (resolved.environment) add(META.environment, ANDROID_STRING_PREFIX + resolved.environment);
  }
  if (metaData.length > 0) application['meta-data'] = metaData;
  else delete application['meta-data'];
  return application;
}

let warned = false;
function warnMissingArtifactSetId(platform, resolved) {
  // With symbol upload the native build generates the id; nothing is missing.
  if (resolved && resolved.uploadSymbols && symbolsOn(resolved)) return;
  if (warned) return;
  warned = true;
  // eslint-disable-next-line no-console
  console.warn(
    `[@getargus/expo] No artifactSetId for ${platform}. Native crash capture still works, but crashes ` +
      'that happen before JavaScript starts cannot be tied to an exact artifact set. ' +
      'Pass { artifactSetId } to the plugin or set ARGUS_ARTIFACT_SET_ID at prebuild time.'
  );
}

/** @type {import('expo/config-plugins').ConfigPlugin<ArgusPluginProps | void>} */
const withArgusObservability = (config, props) => {
  // Required lazily so the pure helpers above can be tested without Expo installed.
  const { withInfoPlist, withAndroidManifest, withPodfileProperties, withGradleProperties, withXcodeProject, withAppBuildGradle, AndroidConfig } = require('expo/config-plugins');
  const wanted = resolveProps(props, 'ios', process.env);
  if (wanted.rustCore && wanted.enabled) assertNativeCorePresent(require('node:path').resolve(__dirname, '..'));

  config = withInfoPlist(config, (mod) => {
    const resolved = resolveProps(props, 'ios', process.env);
    if (!resolved.artifactSetId && resolved.enabled) warnMissingArtifactSetId('ios', resolved);
    mod.modResults = applyInfoPlist(mod.modResults, resolved);
    return mod;
  });

  config = withAndroidManifest(config, (mod) => {
    const resolved = resolveProps(props, 'android', process.env);
    if (!resolved.artifactSetId && resolved.enabled) warnMissingArtifactSetId('android', resolved);
    const application = AndroidConfig.Manifest.getMainApplicationOrThrow(mod.modResults);
    applyAndroidApplication(application, resolved);
    return mod;
  });

  // Always applied, so that switching the option off removes the build-time switch again.
  config = withPodfileProperties(config, (mod) => {
    mod.modResults = applyPodfileProperties(mod.modResults, resolveProps(props, 'ios', process.env));
    return mod;
  });

  config = withGradleProperties(config, (mod) => {
    mod.modResults = applyGradleProperties(mod.modResults, resolveProps(props, 'android', process.env));
    return mod;
  });

  config = withXcodeProject(config, (mod) => {
    const resolved = resolveProps(props, 'ios', process.env);
    const { bundleFound } = applyXcodeProject(mod.modResults, resolved);
    if (!bundleFound && symbolsOn(resolved)) {
      // eslint-disable-next-line no-console
      console.warn('[@getargus/expo] no "Bundle React Native code and images" phase found: export SOURCEMAP_FILE for the JS bundle yourself, or JS frames of Release builds stay minified.');
    }
    return mod;
  });

  config = withAppBuildGradle(config, (mod) => {
    const resolved = resolveProps(props, 'android', process.env);
    if (mod.modResults.language !== 'groovy') {
      if (symbolsOn(resolved)) {
        // eslint-disable-next-line no-console
        console.warn('[@getargus/expo] app/build.gradle is not Groovy: apply @getargus/expo/android/argus.gradle yourself for symbol upload.');
      }
      return mod;
    }
    mod.modResults.contents = applyAppBuildGradle(mod.modResults.contents, resolved);
    return mod;
  });

  return config;
};

module.exports = withArgusObservability;
module.exports.default = withArgusObservability;
module.exports.resolveProps = resolveProps;
module.exports.applyInfoPlist = applyInfoPlist;
module.exports.applyAndroidApplication = applyAndroidApplication;
module.exports.applyPodfileProperties = applyPodfileProperties;
module.exports.applyGradleProperties = applyGradleProperties;
module.exports.applyXcodeProject = applyXcodeProject;
module.exports.applyBundlePhaseScript = applyBundlePhaseScript;
module.exports.applyAppBuildGradle = applyAppBuildGradle;
module.exports.PHASE_NAME = PHASE_NAME;
module.exports.SOURCEMAP_LINE = SOURCEMAP_LINE;
module.exports.BUILD_PROPERTY = BUILD_PROPERTY;
module.exports.PLIST = PLIST;
module.exports.META = META;
module.exports.ANDROID_STRING_PREFIX = ANDROID_STRING_PREFIX;
