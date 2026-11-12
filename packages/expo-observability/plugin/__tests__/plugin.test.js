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
