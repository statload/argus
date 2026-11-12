import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import vm from 'node:vm';
import { afterEach, describe, expect, it } from 'vitest';
import { ARTIFACT_SET_GLOBAL, artifactSetPrelude, injectArtifactSetId, isValidArtifactSetId, newArtifactSetId, resolveArtifactSetId, writeArtifactSetModule } from '../src/index';
import { cleanup, tree } from './util';

afterEach(cleanup);

describe('artifact set ids', () => {
  it('newArtifactSetId: <clean prefix>-<uuidv7 hex>, valid per artifacts-v1, unique and time ordered', () => {
    const id = newArtifactSetId('ios 1.2.0/34!');
    expect(id).toMatch(/^ios1.2.034-[0-9a-f]{12}7[0-9a-f]{3}[89ab][0-9a-f]{15}$/);
    expect(isValidArtifactSetId(id)).toBe(true);
    expect(newArtifactSetId('')).toMatch(/^build-[0-9a-f]{32}$/);
    expect(newArtifactSetId('x'.repeat(200)).length).toBe(80 + 1 + 32);
    const ids = new Set(Array.from({ length: 200 }, () => newArtifactSetId('b')));
    expect(ids.size).toBe(200);
    expect(newArtifactSetId('b', 1_000) < newArtifactSetId('b', 2_000)).toBe(true);
    expect(parseInt(newArtifactSetId('b', 0x0123456789ab).slice(2, 14), 16)).toBe(0x0123456789ab);
  });

  it('validation follows the protocol charset and length', () => {
    expect(isValidArtifactSetId('ios-1.2.0-34:ota_7f3a')).toBe(true);
    for (const bad of ['', 'has space', 'slash/id', 'x'.repeat(129), undefined, 5]) expect(isValidArtifactSetId(bad)).toBe(false);
  });

  it('resolveArtifactSetId: platform env → generic env → option', () => {
    const env = { ARGUS_ARTIFACT_SET_ID_IOS: 'env-ios', ARGUS_ARTIFACT_SET_ID: 'env-generic' };
    expect(resolveArtifactSetId('opt', 'ios', env)).toBe('env-ios');
    expect(resolveArtifactSetId('opt', 'android', env)).toBe('env-generic');
    expect(resolveArtifactSetId({ ios: 'opt-ios', android: 'opt-android' }, 'android', {})).toBe('opt-android');
    expect(resolveArtifactSetId((p) => `fn-${p}`, 'web', {})).toBe('fn-web');
    expect(resolveArtifactSetId({ ios: 'only-ios' }, 'android', {})).toBeUndefined();
    expect(() => resolveArtifactSetId('bad id', 'ios', {})).toThrow(/invalid artifact set id for ios/);
  });

  it('the prelude defines the global when evaluated as a script', () => {
    for (const sandbox of [{}, { globalThis: undefined, global: {} as Record<string, unknown> }] as Record<string, unknown>[]) {
      const ctx = vm.createContext(sandbox);
      vm.runInContext(artifactSetPrelude('set-1'), ctx);
      const target = (sandbox.global as Record<string, unknown> | undefined) ?? (vm.runInContext('globalThis', ctx) as Record<string, unknown>);
      expect(target[ARTIFACT_SET_GLOBAL] ?? vm.runInContext(`this.${ARTIFACT_SET_GLOBAL}`, ctx)).toBe('set-1');
    }
    expect(() => artifactSetPrelude('"; alert(1); "')).toThrow();
  });

  it('writeArtifactSetModule generates a source file, is idempotent, and never patches foreign files', () => {
    const root = tree({ 'dist/main.jsbundle': 'var bundle = 1;' });
    const file = join(root, '.argus/argus-artifact-set.ios.js');
    expect(writeArtifactSetModule({ file, artifactSetId: 'set-1' })).toEqual({ file, changed: true });
    expect(readFileSync(file, 'utf8')).toBe(artifactSetPrelude('set-1'));
    expect(writeArtifactSetModule({ file, artifactSetId: 'set-1' }).changed).toBe(false);
    expect(injectArtifactSetId({ file, artifactSetId: 'set-2' }).changed).toBe(true); // our own file may be regenerated
    // A built bundle (or anything we did not generate) is refused and left byte-identical.
    const bundle = join(root, 'dist/main.jsbundle');
    expect(() => writeArtifactSetModule({ file: bundle, artifactSetId: 'set-1' })).toThrow(/refusing to overwrite/);
    expect(readFileSync(bundle, 'utf8')).toBe('var bundle = 1;');
    writeFileSync(file, '// hand written');
    expect(() => writeArtifactSetModule({ file, artifactSetId: 'set-3' })).toThrow(/refusing to overwrite/);
  });
});
