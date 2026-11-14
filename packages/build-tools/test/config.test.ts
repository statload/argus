import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { artifactSetPrelude } from '../src/index';
import { withArgus as withMetro } from '../src/metro';
import { nextArtifactSetIds, withArgus as withNext } from '../src/next';
import { cleanup, tree } from './util';

afterEach(cleanup);

describe('Metro withArgus', () => {
  it('adds a generated per-platform polyfill AFTER the existing ones and keeps the rest of the config', () => {
    const root = tree({ 'package.json': '{}' });
    const previous = vi.fn((_ctx: { platform?: string | null }) => ['/rn/polyfills/console.js', '/rn/polyfills/error-guard.js']);
    const base = { projectRoot: root, resolver: { sourceExts: ['ts'] }, serializer: { getPolyfills: previous, customSerializer: 'keep' } };
    const config = withMetro(base, { artifactSetId: { ios: 'ios-set', android: 'android-set' }, env: {} });
    expect(config.resolver).toBe(base.resolver);
    expect(config.serializer.customSerializer).toBe('keep');
    expect(base.serializer.getPolyfills).toBe(previous); // input not mutated
    const ios = config.serializer.getPolyfills({ platform: 'ios' });
    const android = config.serializer.getPolyfills({ platform: 'android' });
    expect(ios).toEqual(['/rn/polyfills/console.js', '/rn/polyfills/error-guard.js', join(root, '.argus/argus-artifact-set.ios.js')]);
    expect(android.at(-1)).toBe(join(root, '.argus/argus-artifact-set.android.js'));
    expect(previous).toHaveBeenCalledWith({ platform: 'ios' });
    // The files exist at config time (before Metro crawls) and carry the platform's own id.
    expect(readFileSync(ios.at(-1)!, 'utf8')).toBe(artifactSetPrelude('ios-set'));
    expect(readFileSync(android.at(-1)!, 'utf8')).toBe(artifactSetPrelude('android-set'));
    expect(existsSync(join(root, '.argus/argus-artifact-set.web.js'))).toBe(false);
  });

  it('environment wins (CI injects the id generated at build start)', () => {
    const root = tree({});
    const config = withMetro({ projectRoot: root, serializer: { getPolyfills: (_c: unknown) => [] as string[] } }, { artifactSetId: 'from-config', env: { ARGUS_ARTIFACT_SET_ID_ANDROID: 'from-ci' } });
    expect(readFileSync(config.serializer.getPolyfills({ platform: 'android' })[0]!, 'utf8')).toContain('"from-ci"');
    expect(readFileSync(config.serializer.getPolyfills({ platform: 'ios' })[0]!, 'utf8')).toContain('"from-config"');
  });

  it('a platform without an id keeps its polyfills untouched and warns once', () => {
    const root = tree({});
    const onMissing = vi.fn();
    const config = withMetro({ projectRoot: root, serializer: { getPolyfills: (_c: unknown) => ['/p.js'] } }, { artifactSetId: { ios: 'ios-set' }, env: {}, onMissing });
    expect(config.serializer.getPolyfills({ platform: 'android' })).toEqual(['/p.js']);
    config.serializer.getPolyfills({ platform: 'android' });
    expect(onMissing).toHaveBeenCalledTimes(1);
    expect(onMissing).toHaveBeenCalledWith('android');
  });

  it("falls back to React Native's default polyfills when the config has none, instead of dropping them", () => {
    const root = tree({ 'package.json': '{}' });
    mkdirSync(join(root, 'node_modules/@react-native/js-polyfills'), { recursive: true });
    writeFileSync(join(root, 'node_modules/@react-native/js-polyfills/index.js'), "module.exports = () => ['/rn/console.js'];");
    const withDefaults = withMetro({ projectRoot: root }, { artifactSetId: 'set-1', env: {} });
    expect(withDefaults.serializer.getPolyfills({ platform: 'ios' })).toEqual(['/rn/console.js', join(root, '.argus/argus-artifact-set.ios.js')]);
    const bare = tree({});
    // No previous hook and no resolvable default: ours is still added last, nothing throws.
    expect(withMetro({ projectRoot: bare }, { artifactSetId: 'set-1', env: {} }).serializer.getPolyfills({ platform: 'ios' }).at(-1)).toBe(join(bare, '.argus/argus-artifact-set.ios.js'));
  });

  it('rejects an invalid id at config time', () => {
    expect(() => withMetro({ projectRoot: tree({}) }, { artifactSetId: 'not valid', env: {} })).toThrow(/invalid artifact set id/);
  });
});

describe('Next withArgus', () => {
  it('passes both ids through `env`, keeping user config; browser maps only when asked for or uploading', () => {
    const config = withNext({ reactStrictMode: true, env: { APP: '1' } }, { artifactSetId: 'web-set', env: {} });
    // No upload credentials: maps left in the output would be served publicly, so none are emitted.
    expect(config).toEqual({
      reactStrictMode: true,
      env: { APP: '1', NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID: 'web-set', ARGUS_SERVER_ARTIFACT_SET_ID: 'web-set-node' },
    });
    expect(withNext({}, { artifactSetId: 'w', browserSourceMaps: true, env: {} }).productionBrowserSourceMaps).toBe(true);
    expect(withNext({}, { artifactSetId: 'w', env: { ARGUS_URL: 'https://a.example.com', ARGUS_UPLOAD_KEY: 'k' } }).productionBrowserSourceMaps).toBe(true);
    expect(config.webpack).toBeUndefined(); // no bundler hook unless asked for
  });

  // An SDK Node loads uncompiled cannot get the id inlined. Next 15.5.29 still compiles the
  // instrumentation's `@getargus/node/next` (scripts/next-matrix, build `external`): a note, once.
  it('notes once when @getargus/node is external (if loaded uncompiled, register() cannot get the id)', () => {
    const log: string[] = [];
    const env: Record<string, string | undefined> = { NODE_ENV: 'production' };
    const options = { artifactSetId: 'web-set', env, log: (l: string) => log.push(l) };
    withNext({ serverExternalPackages: ['sharp', '@getargus/node'] }, options);
    withNext({ serverExternalPackages: ['@getargus/node'] }, options); // build workers evaluate the config again
    expect(log).toHaveLength(1);
    expect(log[0]).toContain('serverExternalPackages');
    expect(log[0]).toContain('register({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID })');
    expect(log[0]).toContain('ARGUS_SERVER_ARTIFACT_SET_ID=web-set-node');

    const quiet: string[] = [];
    const say = (l: string) => quiet.push(l);
    withNext({ serverExternalPackages: ['sharp'] }, { artifactSetId: 'w', env: { NODE_ENV: 'production' }, log: say });
    withNext({ serverExternalPackages: ['@getargus/node'] }, { env: { NODE_ENV: 'production' }, log: say }); // no id: nothing to lose
    withNext(() => ({ serverExternalPackages: ['@getargus/node'] }), { artifactSetId: 'w', env: {}, log: say })('phase-development-server');
    expect(quiet).toEqual([]);
    withNext({ experimental: { serverComponentsExternalPackages: ['@getargus/node'] } }, { artifactSetId: 'w', env: { NODE_ENV: 'production' }, log: say });
    expect(quiet).toHaveLength(1); // the older config key counts too
  });

  it('ids: env wins, server id derived unless given; an explicit user choice for source maps is respected', () => {
    expect(nextArtifactSetIds({ artifactSetId: 'cfg', env: { ARGUS_ARTIFACT_SET_ID: 'ci' } })).toEqual({ web: 'ci', node: 'ci-node' });
    expect(nextArtifactSetIds({ artifactSetId: 'cfg', serverArtifactSetId: 'srv', env: {} })).toEqual({ web: 'cfg', node: 'srv' });
    expect(nextArtifactSetIds({ env: {} })).toEqual({ web: undefined, node: undefined });
    expect(withNext({ productionBrowserSourceMaps: false as boolean }, { artifactSetId: 'w', env: {} }).productionBrowserSourceMaps).toBe(false);
    expect(withNext({}, { artifactSetId: 'w', browserSourceMaps: false, env: {} }).productionBrowserSourceMaps).toBeUndefined();
    expect(withNext({}, { env: {} }).env).toEqual({});
  });

  it('serverSourceMaps chains the user webpack hook and only touches the production server compilation', () => {
    const user = vi.fn((c: Record<string, unknown>) => ({ ...c, touched: true }));
    const config = withNext({ webpack: user }, { artifactSetId: 'w', serverSourceMaps: true, env: {} });
    expect(config.webpack!({ devtool: false }, { isServer: true, dev: false })).toEqual({ devtool: 'source-map', touched: true });
    expect(config.webpack!({ devtool: false }, { isServer: false, dev: false })).toEqual({ devtool: false, touched: true });
    expect(config.webpack!({ devtool: 'eval' }, { isServer: true, dev: true })).toEqual({ devtool: 'eval', touched: true });
    expect(user).toHaveBeenCalledTimes(3);
  });

  it('supports config functions (sync and async)', async () => {
    const sync = withNext((phase: string) => ({ env: { PHASE: phase } }), { artifactSetId: 'w', env: {} });
    expect(sync('phase-production-build', {})).toMatchObject({ env: { PHASE: 'phase-production-build', NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID: 'w' } });
    const asyncFn = withNext(async () => ({ env: {} }), { artifactSetId: 'w', env: {} });
    expect(await asyncFn('x', {})).toMatchObject({ env: { NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID: 'w' } });
  });
});
