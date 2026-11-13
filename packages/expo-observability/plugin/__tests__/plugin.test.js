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
  ]);
  assert.equal(plugin.applyAndroidApplication({ $: {} }, plugin.resolveProps({}, 'android', {}))['meta-data'], undefined);
});

test('rustCore switches the runtime flag and the build-time property on, and off again', () => {
  const on = plugin.resolveProps({ rustCore: true, environment: 'production' }, 'ios', {});
  assert.deepEqual(plugin.applyInfoPlist({}, on), { ArgusRustCoreEnabled: true, ArgusEnvironment: 'production' });
  assert.deepEqual(plugin.applyPodfileProperties({}, on), { 'argus.rustCore': 'true' });
  assert.deepEqual(plugin.applyGradleProperties([], on), [{ type: 'property', key: 'argus.rustCore', value: 'true' }]);
  assert.deepEqual(plugin.applyAndroidApplication({ $: {} }, on)['meta-data'], [
    { $: { 'android:name': 'dev.argus.RUST_CORE_ENABLED', 'android:value': 'true' } },
    { $: { 'android:name': 'dev.argus.ENVIRONMENT', 'android:value': 'argus:production' } },
  ]);

  // Prebuild again without the option: every trace of it is removed.
  const off = plugin.resolveProps({}, 'ios', {});
  assert.deepEqual(plugin.applyInfoPlist({ ArgusRustCoreEnabled: true, ArgusEnvironment: 'production' }, off), {});
  assert.deepEqual(plugin.applyPodfileProperties({ 'argus.rustCore': 'true', other: '1' }, off), { other: '1' });
  assert.deepEqual(
    plugin.applyGradleProperties([{ type: 'property', key: 'argus.rustCore', value: 'true' }, { type: 'comment', value: 'x' }], off),
    [{ type: 'comment', value: 'x' }],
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
