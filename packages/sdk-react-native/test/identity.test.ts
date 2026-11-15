import { afterEach, describe, expect, it } from 'vitest';
import { ARTIFACT_SET_GLOBAL, close, getHealth, isOtaLaunch, ready, resolveAppInfo, resolveArtifactSetId, updatesLaunch } from '../src/index';
import { FakeNative, start } from './util';

const g = globalThis as Record<string, unknown>;
const embedded = { updateId: 'embedded-update', runtimeVersion: '1.2.0', isEmbeddedLaunch: true, channel: 'production' };
const ota = { updateId: '7f3a0c1e-0000-4000-8000-000000000001', runtimeVersion: '1.2.0', isEmbeddedLaunch: false, channel: 'production' };
// expo-updates installed but not configured (no updates URL; a store-only app, SaatineKadar 2026-11-15): its
// DisabledUpdatesController says isEmbeddedLaunch false although the embedded bundle runs.
const disabled = { isEnabled: false, updateId: null, runtimeVersion: '1.0.0', isEmbeddedLaunch: false, channel: null };

afterEach(() => {
  close();
  delete g[ARTIFACT_SET_GLOBAL];
});

describe('artifact set resolution', () => {
  it('order: explicit option → id compiled into the bundle → native build id', () => {
    const all = { explicit: 'explicit-1', injected: 'bundle-1', nativeArtifactSetId: 'native-1', updates: embedded };
    expect(resolveArtifactSetId(all)).toEqual({ artifactSetId: 'explicit-1', source: 'option' });
    expect(resolveArtifactSetId({ ...all, explicit: undefined })).toEqual({ artifactSetId: 'bundle-1', source: 'bundle' });
    expect(resolveArtifactSetId({ nativeArtifactSetId: 'native-1', updates: embedded })).toEqual({ artifactSetId: 'native-1', source: 'native' });
    expect(resolveArtifactSetId({ nativeArtifactSetId: 'native-1' })).toEqual({ artifactSetId: 'native-1', source: 'native' });
    expect(resolveArtifactSetId({})).toEqual({ artifactSetId: undefined, source: 'missing' });
    // Invalid ids (artifacts-v1 §1 charset / length) are skipped, not sent.
    expect(resolveArtifactSetId({ explicit: 'has space', injected: 'x'.repeat(129), nativeArtifactSetId: 'native-1' }).source).toBe('native');
  });

  it("OTA launch: the embedded build's id is never used for the update's JS", () => {
    expect(isOtaLaunch(ota)).toBe(true);
    expect(isOtaLaunch(embedded)).toBe(false);
    expect(isOtaLaunch(undefined)).toBe(false);
    expect(resolveArtifactSetId({ injected: 'ota-set-9', nativeArtifactSetId: 'native-1', updates: ota })).toEqual({ artifactSetId: 'ota-set-9', source: 'bundle' });
    expect(resolveArtifactSetId({ nativeArtifactSetId: 'native-1', updates: ota })).toEqual({ artifactSetId: undefined, source: 'missing_ota' });
  });

  it('updates absent, disabled (the store-only shape), enabled + embedded, enabled + OTA', () => {
    expect(updatesLaunch(undefined)).toBe('absent');
    expect(updatesLaunch(null)).toBe('absent');
    expect(updatesLaunch(disabled)).toBe('disabled');
    expect(updatesLaunch({ ...embedded, isEnabled: true })).toBe('embedded');
    expect(updatesLaunch(embedded)).toBe('embedded'); // an older expo-updates without isEnabled
    expect(updatesLaunch({ ...ota, isEnabled: true })).toBe('ota');
    expect(updatesLaunch(ota)).toBe('ota');
    // Disabled wins even with an update id; a non-embedded launch needs the id of the update that runs.
    expect(updatesLaunch({ ...ota, isEnabled: false })).toBe('disabled');
    expect(updatesLaunch({ isEnabled: true, isEmbeddedLaunch: false, updateId: null })).toBe('embedded');
    expect(isOtaLaunch(disabled)).toBe(false);
    const native = { nativeArtifactSetId: 'android-1.0.0-7-abc' };
    expect(resolveArtifactSetId({ ...native })).toEqual({ artifactSetId: 'android-1.0.0-7-abc', source: 'native' });
    expect(resolveArtifactSetId({ ...native, updates: disabled })).toEqual({ artifactSetId: 'android-1.0.0-7-abc', source: 'native' });
    expect(resolveArtifactSetId({ ...native, updates: { ...embedded, isEnabled: true } })).toEqual({ artifactSetId: 'android-1.0.0-7-abc', source: 'native' });
    expect(resolveArtifactSetId({ ...native, updates: { ...ota, isEnabled: true } })).toEqual({ artifactSetId: undefined, source: 'missing_ota' });
    // App info: a disabled expo-updates runs the embedded bundle.
    expect(resolveAppInfo({ version: '1.0.0', build: '7' }, disabled)).toEqual({ version: '1.0.0', build: '7', runtime_version: '1.0.0', is_embedded: true });
    expect(resolveAppInfo(undefined, { isEnabled: true, isEmbeddedLaunch: false, updateId: null })).toBeUndefined();
  });

  it('app info merges caller values with expo-updates constants', () => {
    expect(resolveAppInfo({ version: '1.2.0', build: '34' }, ota)).toEqual({ version: '1.2.0', build: '34', runtime_version: '1.2.0', update_id: ota.updateId, is_embedded: false });
    expect(resolveAppInfo({ version: '1.2.0', runtime_version: 'explicit' }, embedded)).toEqual({ version: '1.2.0', runtime_version: 'explicit', update_id: 'embedded-update', is_embedded: true });
    expect(resolveAppInfo(undefined, { updateId: null, runtimeVersion: null })).toBeUndefined();
  });
});

describe('init: embedded vs OTA', () => {
  const nativeWithBuildId = () => {
    const native = new FakeNative();
    native.runInfo = { ...native.runInfo, artifact_set_id: 'ios-1.2.0-34-embedded' };
    return native;
  };

  it('embedded launch without a bundle id falls back to the native build id (stamped once native answered)', async () => {
    const native = nativeWithBuildId();
    const { client, events } = start({ native, updates: embedded, app: { version: '1.2.0', build: '34' } });
    await ready();
    client.track('x');
    const ev = (await events()).find((e) => e.name === 'x')!;
    expect(ev.artifact_set_id).toBe('ios-1.2.0-34-embedded');
    expect(ev.app).toEqual({ version: '1.2.0', build: '34', runtime_version: '1.2.0', update_id: 'embedded-update', is_embedded: true });
    expect((await getHealth())!.capabilities).toMatchObject({ artifact_set_source: 'native', updates_channel: 'production' });
    // Native already knows its own id: nothing to overwrite there.
    expect(native.contexts.some((c) => 'artifact_set_id' in c.patch)).toBe(false);
  });

  it("OTA launch: events carry the update's id from the bundle, and native is told so crashes of this run point at it", async () => {
    g[ARTIFACT_SET_GLOBAL] = 'ios-1.2.0-34-ota-7f3a';
    const native = nativeWithBuildId();
    const { client, events } = start({ native, updates: ota });
    client.track('early'); // before native answered: the bundle id is already known
    await ready();
    client.track('late');
    const all = await events();
    expect(all.filter((e) => e.kind === 'domain').map((e) => e.artifact_set_id)).toEqual(['ios-1.2.0-34-ota-7f3a', 'ios-1.2.0-34-ota-7f3a']);
    expect(all.find((e) => e.name === 'late')!.app).toMatchObject({ update_id: ota.updateId, is_embedded: false, runtime_version: '1.2.0' });
    expect(native.contexts[0]!.patch.artifact_set_id).toBe('ios-1.2.0-34-ota-7f3a');
    expect((await getHealth())!.capabilities.artifact_set_source).toBe('bundle');
  });

  it('OTA launch with no id in the bundle sends none and says so in health', async () => {
    const native = nativeWithBuildId();
    const { client, events } = start({ native, updates: ota });
    await ready();
    client.track('x');
    expect((await events()).find((e) => e.name === 'x')!.artifact_set_id).toBeUndefined();
    expect((await getHealth())!.capabilities.artifact_set_source).toBe('missing_ota');
  });

  it('expo-updates disabled (no updates URL): the native build id is used and stamped, health says why', async () => {
    const native = new FakeNative();
    native.runInfo = { ...native.runInfo, artifact_set_id: 'android-1.0.0-7-embedded' };
    const { client, events } = start({ native, updates: disabled, app: { version: '1.0.0', build: '7' } });
    await ready();
    client.track('x');
    const ev = (await events()).find((e) => e.name === 'x')!;
    expect(ev.artifact_set_id).toBe('android-1.0.0-7-embedded');
    expect(ev.app).toEqual({ version: '1.0.0', build: '7', runtime_version: '1.0.0', is_embedded: true });
    const caps = (await getHealth())!.capabilities;
    expect(caps).toMatchObject({ artifact_set_source: 'native', updates_launch: 'disabled' });
    expect(caps.updates_channel).toBeUndefined();
    expect(native.contexts.some((c) => 'artifact_set_id' in c.patch)).toBe(false);
  });

  it('health names the launch: absent, embedded, ota', async () => {
    for (const [updates, launch] of [[undefined, 'absent'], [{ ...embedded, isEnabled: true }, 'embedded'], [{ ...ota, isEnabled: true }, 'ota']] as const) {
      start({ native: new FakeNative(), ...(updates ? { updates } : {}) });
      await ready();
      expect((await getHealth())!.capabilities.updates_launch).toBe(launch);
      close();
    }
  });

  it('an explicit option wins over the bundle id', async () => {
    g[ARTIFACT_SET_GLOBAL] = 'bundle-id';
    const { client, events } = start({ artifactSetId: 'explicit-id' });
    client.track('x');
    expect((await events()).find((e) => e.name === 'x')!.artifact_set_id).toBe('explicit-id');
  });
});
