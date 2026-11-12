import { afterEach, describe, expect, it } from 'vitest';
import { ARTIFACT_SET_GLOBAL, close, getHealth, isOtaLaunch, ready, resolveAppInfo, resolveArtifactSetId } from '../src/index';
import { FakeNative, start } from './util';

const g = globalThis as Record<string, unknown>;
const embedded = { updateId: 'embedded-update', runtimeVersion: '1.2.0', isEmbeddedLaunch: true, channel: 'production' };
const ota = { updateId: '7f3a0c1e-0000-4000-8000-000000000001', runtimeVersion: '1.2.0', isEmbeddedLaunch: false, channel: 'production' };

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

  it('an explicit option wins over the bundle id', async () => {
    g[ARTIFACT_SET_GLOBAL] = 'bundle-id';
    const { client, events } = start({ artifactSetId: 'explicit-id' });
    client.track('x');
    expect((await events()).find((e) => e.name === 'x')!.artifact_set_id).toBe('explicit-id');
  });
});
