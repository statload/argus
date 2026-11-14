import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { planNext } from '../src/index';
import { nextUrlPrefix, withArgus } from '../src/next';
import { fakeServer } from './fake-server';
import { MAP, cleanup, tree } from './util';

type Hook = (metadata: { projectDir: string; distDir: string }) => Promise<void>;
const hookOf = (config: Record<string, unknown>): Hook | undefined => (config.compiler as { runAfterProductionCompile?: Hook } | undefined)?.runAfterProductionCompile;

/** What a webpack production build leaves behind, reduced to one chunk per side. */
const built = (): string =>
  tree({
    '.next/static/chunks/main-abc.js': 'console.log(1)',
    '.next/static/chunks/main-abc.js.map': MAP,
    '.next/static/chunks/polyfills.js': 'no map for this one',
    '.next/server/app/page.js': 'module.exports = 1',
    '.next/server/app/page.js.map': MAP.replace('a.ts', 'page.tsx'),
  });

describe('withArgus: upload at the end of the build', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
    cleanup();
  });
  const start = async (opts: Parameters<typeof fakeServer>[0] = {}) => {
    const srv = fakeServer(opts);
    const url = await srv.start();
    stop = srv.stop;
    return { srv, env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test', NODE_ENV: 'production' } as Record<string, string | undefined> };
  };

  it("'auto' without credentials installs nothing, generates nothing and prints nothing", () => {
    const log = vi.fn();
    for (const env of [{}, { ARGUS_URL: 'http://x' }, { ARGUS_UPLOAD_KEY: 'k' }]) {
      const config = withArgus({ compiler: { removeConsole: true } }, { env: { ...env, NODE_ENV: 'production' }, log });
      expect(config.compiler).toEqual({ removeConsole: true });
      expect(config.env).toEqual({});
    }
    expect(hookOf(withArgus({}, { upload: false, env: { ARGUS_URL: 'http://x', ARGUS_UPLOAD_KEY: 'k' } }))).toBeUndefined();
    expect(log).not.toHaveBeenCalled();
  });

  it('uploads both sets once, with a generated id shared by the bundles and the manifests, then removes the browser maps', async () => {
    const { srv, env } = await start();
    const root = built();
    const log: string[] = [];
    const config = withArgus({ compiler: { removeConsole: true } }, { env: { ...env, ARGUS_RELEASE: 'web@1' }, log: (l) => log.push(l) });
    const web = config.env!.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID!;
    expect(web).toMatch(/^next-[0-9a-f]{32}$/);
    expect(config.env!.ARGUS_SERVER_ARTIFACT_SET_ID).toBe(`${web}-node`);
    expect(config.compiler).toMatchObject({ removeConsole: true });

    await hookOf(config)!({ projectDir: root, distDir: join(root, '.next') });

    expect([...srv.sets.keys()].sort()).toEqual([web, `${web}-node`]);
    expect(srv.sets.get(web)!.manifest).toMatchObject({ platform: 'web', release: 'web@1' });
    expect(srv.sets.get(web)!.manifest.files.map((f) => f.bundle_name ?? f.name)).toEqual(['/_next/static/chunks/main-abc.js', '/_next/static/chunks/main-abc.js']);
    expect(srv.sets.get(`${web}-node`)!.manifest.platform).toBe('node');
    expect(srv.requests.filter((r) => r === 'POST /v1/artifact-sets')).toHaveLength(2);
    expect(srv.requests.filter((r) => r.endsWith('/finalize'))).toHaveLength(2);
    // Browser maps are gone (withArgus turned them on), the chunk and the server maps stay.
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js.map'))).toBe(false);
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js'))).toBe(true);
    expect(existsSync(join(root, '.next/server/app/page.js.map'))).toBe(true);
    expect(log.join('\n')).toMatch(/removed 1 browser source map/);
    expect(log.join('\n')).not.toMatch(/uploading |without a source map/);
  });

  it('the id generated in the main process is the one a worker that re-evaluates the config compiles in', async () => {
    const { env } = await start();
    const first = withArgus({}, { env });
    const second = withArgus({}, { env }); // same environment object = an inherited process environment
    expect(second.env).toEqual(first.env);
    // A config function only generates for the production build phase.
    const dev = withArgus((_phase: string) => ({}), { env: { ARGUS_URL: env.ARGUS_URL, ARGUS_UPLOAD_KEY: 'k' } });
    expect(dev('phase-development-server').env).toEqual({});
    expect(dev('phase-production-build').env!.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID).toMatch(/^next-/);
  });

  it('keeps maps the user enabled, honours an explicit id and deleteBrowserMapsAfterUpload, and chains an existing hook', async () => {
    const { srv, env } = await start();
    const root = built();
    const previous = vi.fn(async () => {});
    const config = withArgus({ productionBrowserSourceMaps: true, compiler: { runAfterProductionCompile: previous } }, { artifactSetId: 'cfg-1', env, log: () => {} });
    await hookOf(config)!({ projectDir: root, distDir: join(root, '.next') });
    expect(previous).toHaveBeenCalledTimes(1);
    expect([...srv.sets.keys()].sort()).toEqual(['cfg-1', 'cfg-1-node']);
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js.map'))).toBe(true);

    const other = built();
    await hookOf(withArgus({}, { artifactSetId: 'cfg-2', deleteBrowserMapsAfterUpload: false, env, log: () => {} }))!({ projectDir: other, distDir: join(other, '.next') });
    expect(existsSync(join(other, '.next/static/chunks/main-abc.js.map'))).toBe(true);
  });

  it("a failed upload warns and lets the build continue by default — without leaving maps to be served", async () => {
    const { srv, env } = await start({ down: true });
    const root = built();
    const log: string[] = [];
    await expect(hookOf(withArgus({}, { env, log: (l) => log.push(l) }))!({ projectDir: root, distDir: join(root, '.next') })).resolves.toBeUndefined();
    expect(srv.requests).toEqual(['POST /v1/artifact-sets']); // stops at the first set
    expect(log.join('\n')).toMatch(/warning: source map upload failed, the build continues/);
    expect(log.join('\n')).toMatch(/HTTP 503/);
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js.map'))).toBe(false);
  });

  it("onUploadError: 'fail' rejects (Next fails the build) and leaves the maps for a retry", async () => {
    const { env } = await start({ down: true });
    const root = built();
    const hook = hookOf(withArgus({}, { onUploadError: 'fail', env, log: () => {} }))!;
    await expect(hook({ projectDir: root, distDir: join(root, '.next') })).rejects.toThrow(/Argus: source map upload failed: next:browser was not uploaded/);
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js.map'))).toBe(true);
  });

  it('turns server source maps on for a build that uploads, and accepts a config typed like NextConfig', () => {
    // Shaped like `NextConfig['webpack']`: a context with required fields. Must type-check.
    const typed: { webpack?: ((config: { devtool?: unknown }, context: { dir: string; isServer: boolean; dev: boolean }) => { devtool?: unknown }) | null } = {};
    const config = withArgus(typed, { artifactSetId: 'w', env: { ARGUS_URL: 'http://x', ARGUS_UPLOAD_KEY: 'k' } });
    expect(config.webpack!({ devtool: false }, { dir: '/', isServer: true, dev: false })).toEqual({ devtool: 'source-map' });
    expect(config.webpack!({ devtool: false }, { dir: '/', isServer: false, dev: false })).toEqual({ devtool: false });
    expect(withArgus({}, { artifactSetId: 'w', serverSourceMaps: false, env: { ARGUS_URL: 'http://x', ARGUS_UPLOAD_KEY: 'k' } }).webpack).toBeUndefined();
    expect(withArgus({}, { artifactSetId: 'w', env: {} }).webpack).toBeUndefined();
  });

  it('upload: true without credentials is an upload error, handled by the same policy', async () => {
    const root = built();
    const log: string[] = [];
    await hookOf(withArgus({}, { upload: true, artifactSetId: 'w', env: {}, log: (l) => log.push(l) }))!({ projectDir: root, distDir: join(root, '.next') });
    expect(log.join('\n')).toMatch(/ARGUS_URL and ARGUS_UPLOAD_KEY not set/);
    await expect(hookOf(withArgus({}, { upload: true, onUploadError: 'fail', artifactSetId: 'w', env: {} }))!({ projectDir: root, distDir: join(root, '.next') })).rejects.toThrow(/not set/);
  });

  it('names browser chunks below basePath / the path of assetPrefix', async () => {
    expect(nextUrlPrefix({})).toBe('/_next/');
    expect(nextUrlPrefix({ basePath: '/shop' })).toBe('/shop/_next/');
    expect(nextUrlPrefix({ basePath: '/shop', assetPrefix: 'https://cdn.example.com/assets/' })).toBe('/assets/_next/');
    expect(nextUrlPrefix({ assetPrefix: 'https://cdn.example.com' })).toBe('/_next/');
    const { srv, env } = await start();
    const root = built();
    await hookOf(withArgus({ basePath: '/shop' }, { artifactSetId: 'w', env, log: () => {} }))!({ projectDir: root, distDir: join(root, '.next') });
    expect(srv.sets.get('w')!.manifest.files[0]!.name).toBe('/shop/_next/static/chunks/main-abc.js');
  });
});

describe('Turbopack output', () => {
  afterEach(cleanup);

  it('pairs a chunk with a map named by another hash through the sourceMappingURL comment', async () => {
    const root = tree({
      '.next/static/chunks/21179925ee9e7080.js': 'console.log(1)\n\n//# sourceMappingURL=4b861d6c67a788ca.js.map',
      '.next/static/chunks/4b861d6c67a788ca.js.map': MAP,
      '.next/static/chunks/turbopack-500ae11b36439fe4.js': 'runtime, no map',
      '.next/static/chunks/orphan.js.map': MAP,
    });
    const [browser] = planNext({ projectDir: root, artifactSetId: 'w' });
    const map = join(root, '.next/static/chunks/4b861d6c67a788ca.js.map');
    expect(browser!.generatedFor).toEqual({ [map]: join(root, '.next/static/chunks/21179925ee9e7080.js') });
    expect(browser!.files.map((f) => f.kind).sort()).toEqual(['js_bundle', 'sourcemap', 'sourcemap']);
    expect(browser!.warnings.join('\n')).toMatch(/orphan\.js\.map has no generated file next to it/);
    expect(browser!.warnings.join('\n')).toMatch(/1 JS file\(s\) without a source map/);
    const { buildManifest } = await import('../src/index');
    const files = (await buildManifest(browser!)).manifest.files as { kind: string; name: string; bundle_name?: string }[];
    // The frame says 2117….js; that is the name the map must answer to.
    expect(files.find((f) => f.name === 'static/chunks/4b861d6c67a788ca.js.map')!.bundle_name).toBe('/_next/static/chunks/21179925ee9e7080.js');
    expect(files.some((f) => f.kind === 'js_bundle' && f.name === '/_next/static/chunks/21179925ee9e7080.js')).toBe(true);
  });

  it("'auto' uploads such a plan over HTTP even when ARGUS_BIN names the CLI (which cannot pair them)", async () => {
    const srv = fakeServer();
    const url = await srv.start();
    try {
      const root = tree({
        '.next/static/chunks/21179925ee9e7080.js': 'console.log(1)\n\n//# sourceMappingURL=4b861d6c67a788ca.js.map',
        '.next/static/chunks/4b861d6c67a788ca.js.map': MAP,
        '.next/server/app/page.js': 'e',
        '.next/server/app/page.js.map': MAP,
      });
      const { runUploads } = await import('../src/index');
      const exec = vi.fn(async () => 0);
      const results = await runUploads(planNext({ projectDir: root, artifactSetId: 'w' }), { env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test', ARGUS_BIN: '/opt/argus' }, exec, log: () => {} });
      // The browser plan (renamed maps) went over HTTP; the server plan (plain pairs) to the CLI.
      expect(results.map((r) => r.command.startsWith('http upload'))).toEqual([true, false]);
      expect(srv.sets.has('w')).toBe(true);
      expect(exec).toHaveBeenCalledTimes(1);
    } finally {
      await srv.stop();
    }
  });
});
