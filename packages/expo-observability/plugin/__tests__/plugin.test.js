// Run with: node --test plugin/__tests__/   (no dependencies; Expo is not required for these)
const assert = require('node:assert/strict');
const test = require('node:test');

const plugin = require('../index.js');

test('environment overrides props, per-platform env wins', () => {
  const env = { ARGUS_ARTIFACT_SET_ID: 'generic-1', ARGUS_ARTIFACT_SET_ID_IOS: 'ios-1.2.0-34' };
  assert.equal(plugin.resolveProps({ artifactSetId: 'from-props' }, 'ios', env).artifactSetId, 'ios-1.2.0-34');
  assert.equal(plugin.resolveProps({ artifactSetId: 'from-props' }, 'android', env).artifactSetId, 'generic-1');
  assert.equal(plugin.resolveProps({ android: { artifactSetId: 'a-1' } }, 'android', {}).artifactSetId, 'a-1');
  assert.equal(plugin.resolveProps(undefined, 'ios', {}).enabled, true);
});

test('invalid ids are rejected at prebuild time', () => {
  assert.throws(() => plugin.resolveProps({ artifactSetId: 'has space' }, 'ios', {}), /invalid artifactSetId/);
  assert.throws(() => plugin.resolveProps({ artifactSetId: 'x'.repeat(129) }, 'ios', {}), /invalid artifactSetId/);
  assert.throws(() => plugin.resolveProps({ ios: { maxCrashReports: 0 } }, 'ios', {}), /maxCrashReports/);
});

test('Info.plist keys are written and stale keys removed', () => {
  const before = { CFBundleName: 'App', ArgusArtifactSetId: 'stale', ArgusNativeCaptureEnabled: false };
  const after = plugin.applyInfoPlist(before, {
    artifactSetId: 'ios-1.2.0-34',
    release: 'app@1.2.0+34',
    enabled: true,
    maxCrashReports: 5,
  });
  assert.deepEqual(after, {
    CFBundleName: 'App',
    ArgusArtifactSetId: 'ios-1.2.0-34',
    ArgusRelease: 'app@1.2.0+34',
    ArgusMaxCrashReports: 5,
  });
  assert.equal(before.ArgusArtifactSetId, 'stale', 'input is not mutated');
  assert.equal(plugin.applyInfoPlist({}, { artifactSetId: '', release: '', enabled: false }).ArgusNativeCaptureEnabled, false);
});

test('Android meta-data is prefixed, idempotent and keeps foreign entries', () => {
  const application = {
    $: { 'android:name': '.MainApplication' },
    'meta-data': [
      { $: { 'android:name': 'other.KEY', 'android:value': 'keep' } },
      { $: { 'android:name': 'dev.argus.ARTIFACT_SET_ID', 'android:value': 'argus:stale' } },
    ],
  };
  const resolved = { artifactSetId: '1.10', release: '', enabled: true };
  plugin.applyAndroidApplication(application, resolved);
  plugin.applyAndroidApplication(application, resolved);
  assert.deepEqual(application['meta-data'], [
    { $: { 'android:name': 'other.KEY', 'android:value': 'keep' } },
    { $: { 'android:name': 'dev.argus.ARTIFACT_SET_ID', 'android:value': 'argus:1.10' } },
  ]);
  const disabled = plugin.applyAndroidApplication({ $: {} }, { artifactSetId: '', release: '', enabled: false });
  assert.deepEqual(disabled['meta-data'], [{ $: { 'android:name': 'dev.argus.NATIVE_CAPTURE_ENABLED', 'android:value': 'false' } }]);
});

test('rustCore is off by default and writes nothing', () => {
  const resolved = plugin.resolveProps({ artifactSetId: 'a' }, 'ios', {});
  assert.equal(resolved.rustCore, false);
  assert.deepEqual(plugin.applyInfoPlist({}, resolved), { ArgusArtifactSetId: 'a' });
  assert.deepEqual(plugin.applyPodfileProperties({ 'expo.jsEngine': 'hermes' }, resolved), { 'expo.jsEngine': 'hermes' });
  assert.deepEqual(plugin.applyGradleProperties([{ type: 'property', key: 'newArchEnabled', value: 'true' }], resolved), [
    { type: 'property', key: 'newArchEnabled', value: 'true' },
    { type: 'property', key: 'argus.symbolUpload', value: 'auto' },
    { type: 'property', key: 'argus.artifactSetId', value: 'a' },
  ]);
  assert.equal(plugin.applyAndroidApplication({ $: {} }, plugin.resolveProps({ uploadSymbols: false }, 'android', {}))['meta-data'], undefined);
});

test('rustCore switches the runtime flag and the build-time property on, and off again', () => {
  const on = plugin.resolveProps({ rustCore: true, environment: 'production' }, 'ios', {});
  assert.deepEqual(plugin.applyInfoPlist({}, on), { ArgusRustCoreEnabled: true, ArgusEnvironment: 'production' });
  assert.deepEqual(plugin.applyPodfileProperties({}, on), { 'argus.rustCore': 'true' });
  assert.deepEqual(plugin.applyGradleProperties([], on), [
    { type: 'property', key: 'argus.rustCore', value: 'true' },
    { type: 'property', key: 'argus.symbolUpload', value: 'auto' },
  ]);
  assert.deepEqual(plugin.applyAndroidApplication({ $: {} }, on)['meta-data'], [
    { $: { 'android:name': 'dev.argus.ARTIFACT_SET_ID', 'android:value': 'argus:${argusArtifactSetId}' } },
    { $: { 'android:name': 'dev.argus.RUST_CORE_ENABLED', 'android:value': 'true' } },
    { $: { 'android:name': 'dev.argus.ENVIRONMENT', 'android:value': 'argus:production' } },
  ]);

  // Prebuild again without the option: every trace of it is removed.
  const off = plugin.resolveProps({}, 'ios', {});
  assert.deepEqual(plugin.applyInfoPlist({ ArgusRustCoreEnabled: true, ArgusEnvironment: 'production' }, off), {});
  assert.deepEqual(plugin.applyPodfileProperties({ 'argus.rustCore': 'true', other: '1' }, off), { other: '1' });
  assert.deepEqual(
    plugin.applyGradleProperties([{ type: 'property', key: 'argus.rustCore', value: 'true' }, { type: 'comment', value: 'x' }], off),
    [{ type: 'comment', value: 'x' }, { type: 'property', key: 'argus.symbolUpload', value: 'auto' }],
  );
});

test('the environment decides rustCore over the props; a disabled module never links the core', () => {
  assert.equal(plugin.resolveProps({}, 'ios', { ARGUS_RUST_CORE: '1' }).rustCore, true);
  assert.equal(plugin.resolveProps({ rustCore: true }, 'android', { ARGUS_RUST_CORE: '0' }).rustCore, false);
  assert.equal(plugin.resolveProps({ rustCore: 'yes' }, 'ios', {}).rustCore, false);
  assert.equal(plugin.resolveProps({}, 'ios', { ARGUS_ENVIRONMENT: 'staging' }).environment, 'staging');
  assert.throws(() => plugin.resolveProps({ environment: 'e'.repeat(65) }, 'ios', {}), /environment/);
  const disabled = plugin.resolveProps({ rustCore: true, enabled: false }, 'ios', {});
  assert.deepEqual(plugin.applyPodfileProperties({}, disabled), {});
  assert.deepEqual(plugin.applyInfoPlist({}, disabled), { ArgusNativeCaptureEnabled: false });
});

/** The slice of the `xcode` package's project object the plugin uses. */
function fakeXcodeProject(bundleScript) {
  const objects = {
    PBXShellScriptBuildPhase: {
      B1: { isa: 'PBXShellScriptBuildPhase', name: '"Bundle React Native code and images"', shellScript: JSON.stringify(bundleScript) },
      B1_comment: 'Bundle React Native code and images',
    },
    PBXNativeTarget: { T1: { buildPhases: [{ value: 'B1', comment: 'Bundle React Native code and images' }] }, T1_comment: 'App' },
  };
  let n = 0;
  return {
    hash: { project: { objects } },
    getFirstTarget: () => ({ uuid: 'T1' }),
    addBuildPhase(files, isa, name, target, opts) {
      const key = `A${++n}`;
      objects[isa][key] = { isa, name: JSON.stringify(name), shellPath: opts.shellPath, shellScript: JSON.stringify(opts.shellScript), inputPaths: opts.inputPaths };
      objects[isa][`${key}_comment`] = name;
      objects.PBXNativeTarget[target].buildPhases.push({ value: key, comment: name });
      return { uuid: key, buildPhase: objects[isa][key] };
    },
  };
}

const argusPhases = (phases) => Object.keys(phases).filter((k) => !k.endsWith('_comment') && JSON.parse(phases[k].name) === plugin.PHASE_NAME);

test('uploadSymbols: iOS bundle phase writes the Hermes map, the Argus phase runs last, idempotently', () => {
  const bundle = 'set -e\nexport PROJECT_ROOT="$PROJECT_DIR"/..\n`"$NODE_BINARY" --print "require(\'path\').dirname(require.resolve(\'react-native/package.json\')) + \'/scripts/react-native-xcode.sh\'"`\n';
  const project = fakeXcodeProject(bundle);
  const on = plugin.resolveProps({}, 'ios', {});
  assert.equal(on.uploadSymbols, 'auto');
  plugin.applyXcodeProject(project, on);
  plugin.applyXcodeProject(project, on);
  const phases = project.hash.project.objects.PBXShellScriptBuildPhase;
  const script = JSON.parse(phases.B1.shellScript);
  assert.equal(script.split(plugin.SOURCEMAP_LINE).length, 2, 'SOURCEMAP_FILE exported exactly once');
  assert.ok(script.indexOf(plugin.SOURCEMAP_LINE) < script.indexOf('react-native-xcode.sh'), 'before the bundler runs');
  const argus = argusPhases(phases);
  assert.equal(argus.length, 1, 'one Argus phase after two prebuilds');
  const order = project.hash.project.objects.PBXNativeTarget.T1.buildPhases.map((p) => p.value);
  assert.equal(order.at(-1), argus[0], 'Argus phase is last');
  assert.equal(phases[argus[0]].alwaysOutOfDate, 1, 'runs on every build');
  const ours = JSON.parse(phases[argus[0]].shellScript);
  assert.match(ours, /ARGUS_SYMBOL_UPLOAD:-auto/);
  assert.match(ours, /build-hook\.js.*xcode/);
  assert.doesNotMatch(ours, /ARGUS_UPLOAD_KEY=/, 'no credentials in the project');

  plugin.applyXcodeProject(project, plugin.resolveProps({ uploadSymbols: 'required' }, 'ios', {}));
  const again = argusPhases(phases);
  assert.equal(again.length, 1);
  assert.match(JSON.parse(phases[again[0]].shellScript), /ARGUS_SYMBOL_UPLOAD:-required/);

  // Switched off: both edits disappear.
  plugin.applyXcodeProject(project, plugin.resolveProps({ uploadSymbols: false }, 'ios', {}));
  assert.equal(Object.keys(phases).filter((k) => !k.endsWith('_comment')).length, 1);
  assert.equal(JSON.parse(phases.B1.shellScript), bundle);
  assert.throws(() => plugin.resolveProps({ uploadSymbols: 'yes' }, 'ios', {}), /uploadSymbols/);
});

test('uploadSymbols: Android applies argus.gradle once, a manifest placeholder replaces a fixed id', () => {
  const gradle = 'apply plugin: "com.android.application"\nandroid {}\n';
  const on = plugin.resolveProps({ artifactSetId: 'given-1' }, 'android', {});
  const once = plugin.applyAppBuildGradle(gradle, on);
  assert.equal(plugin.applyAppBuildGradle(once, on), once, 'idempotent');
  assert.match(once, /require\.resolve\('@getargus\/expo\/android\/argus\.gradle'\)/);
  assert.equal(plugin.applyAppBuildGradle(once, plugin.resolveProps({ uploadSymbols: false }, 'android', {})), gradle);
  const meta = plugin.applyAndroidApplication({ $: {} }, on)['meta-data'];
  assert.deepEqual(meta, [{ $: { 'android:name': 'dev.argus.ARTIFACT_SET_ID', 'android:value': 'argus:${argusArtifactSetId}' } }]);
  // The prebuild-time id becomes the Gradle default (the build environment still wins in argus.gradle).
  assert.deepEqual(plugin.applyGradleProperties([], on), [
    { type: 'property', key: 'argus.symbolUpload', value: 'auto' },
    { type: 'property', key: 'argus.artifactSetId', value: 'given-1' },
  ]);
  const off = plugin.resolveProps({ artifactSetId: 'given-1', uploadSymbols: false }, 'android', {});
  assert.deepEqual(plugin.applyAndroidApplication({ $: {} }, off)['meta-data'], [{ $: { 'android:name': 'dev.argus.ARTIFACT_SET_ID', 'android:value': 'argus:given-1' } }]);
  assert.deepEqual(plugin.applyGradleProperties([], off), []);
});
