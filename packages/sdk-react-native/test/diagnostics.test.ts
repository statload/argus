import { afterEach, describe, expect, it } from 'vitest';
import { close, getDiagnostics, ready } from '../src/index';
import { FakeNative, nodeSqliteDriver, start } from './util';

afterEach(() => close());

describe('React Native / Expo diagnostics (JS level, with the package test doubles)', () => {
  it('native module absent and the persistent queue disabled: both named, with what to rebuild / install', async () => {
    const native = new FakeNative();
    native.available = false; // what a JS bundle in Expo Go, or a binary built without @getargus/expo, sees
    start({ native, platform: 'android', release: 'app@1.0.0', artifactSetId: 'android-1', persist: false });
    await ready();
    const d = await getDiagnostics();
    expect(d.capabilities).toMatchObject({ native_module: false, native_crash_capture: false, durable_spool: false });
    const codes = d.problems.map((p) => p.code);
    expect(codes).toEqual(expect.arrayContaining(['native_module_absent', 'queue_not_durable']));
    expect(d.problems.find((p) => p.code === 'native_module_absent')!.fix).toContain('rebuild the binary');
    expect(d.queue).toMatchObject({ storage: 'memory', durable: false });
  });

  it('native module present and a SQLite queue: no native or queue problem', async () => {
    const native = new FakeNative();
    native.runInfo.platform = 'android';
    start({ native, platform: 'android', release: 'app@1.0.0', artifactSetId: 'android-1', persist: true, sqlite: nodeSqliteDriver() });
    await ready();
    const d = await getDiagnostics();
    expect(d.capabilities.native_module).toBe(true);
    const codes = d.problems.map((p) => p.code);
    expect(codes).not.toContain('native_module_absent');
    expect(codes).not.toContain('queue_not_durable');
  });
});
