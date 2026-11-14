import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { classifyArtifact, manifestName, planExpoExport, planFiles, planNative, planNext, runUploads, uploadArgs } from '../src/index';
import { main, parseArgs } from '../src/cli';
import { MAP, cleanup, tree } from './util';

afterEach(cleanup);

const names = (plan: { files: { path: string }[] }, root: string) => plan.files.map((f) => f.path.slice(root.length + 1));

function nextTree(): string {
  return tree({
    '.next/BUILD_ID': 'abc',
    '.next/static/chunks/app-123.js': 'a',
    '.next/static/chunks/app-123.js.map': MAP,
    '.next/static/chunks/pages/_app-9.js': 'b',
    '.next/static/chunks/pages/_app-9.js.map': MAP,
    '.next/static/chunks/nomap-1.js': 'c',
    '.next/static/css/app.css': 'd',
    '.next/static/css/app.css.map': MAP,
    '.next/server/app/page.js': 'e',
    '.next/server/app/page.js.map': MAP,
    '.next/server/chunks/42.js': 'f',
    '.next/server/chunks/42.js.map': MAP,
    '.next/server/pages-manifest.json': '{}',
    '.next/cache/webpack/x.js.map': MAP,
    'node_modules/dep/index.js.map': MAP,
  });
}

describe('classifyArtifact mirrors the Rust CLI', () => {
  it('classifies by name / location', () => {
    expect(classifyArtifact('a/b/app.js.map')).toBe('sourcemap');
    expect(classifyArtifact('out/mapping.txt')).toBe('proguard');
    expect(classifyArtifact('lib/arm64-v8a/libapp.so')).toBe('elf');
    expect(classifyArtifact('App.app.dSYM/Contents/Resources/DWARF/App')).toBe('dsym');
    expect(classifyArtifact('App.app.dSYM/Contents/Info.plist')).toBeUndefined();
    for (const f of ['x.js', 'x.mjs', 'x.cjs', 'index.android.bundle', 'main.jsbundle', 'entry-1.hbc']) expect(classifyArtifact(f)).toBe('js_bundle');
    expect(classifyArtifact('readme.md')).toBeUndefined();
  });
});

describe('Next: browser and server chunks never share a namespace', () => {
  it('two plans, two sets, different naming', () => {
    const root = nextTree();
    const [browser, server] = planNext({ projectDir: root, artifactSetId: 'web-1', release: 'web@1.0.0', gitSha: 'abc123' });
    expect(browser).toMatchObject({ label: 'next:browser', artifactSetId: 'web-1', platform: 'web', stripPrefix: join(root, '.next'), urlPrefix: '/_next/' });
    expect(server).toMatchObject({ label: 'next:server', artifactSetId: 'web-1-node', platform: 'node', stripPrefix: root, urlPrefix: '' });
    expect(names(browser!, root)).toEqual([
      '.next/static/chunks/app-123.js',
      '.next/static/chunks/app-123.js.map',
      '.next/static/chunks/pages/_app-9.js',
      '.next/static/chunks/pages/_app-9.js.map',
    ]);
    expect(names(server!, root)).toEqual(['.next/server/app/page.js', '.next/server/app/page.js.map', '.next/server/chunks/42.js', '.next/server/chunks/42.js.map']);
    // No file is in both sets; CSS maps, the build cache and node_modules are not uploaded.
    expect(browser!.paths.filter((p) => server!.paths.includes(p))).toEqual([]);
    expect(browser!.warnings).toEqual(['next:browser: 1 JS file(s) without a source map were skipped']);
    // The names frames will be matched against.
    expect(manifestName(browser!, join(root, '.next/static/chunks/app-123.js.map'))).toBe('/_next/static/chunks/app-123.js');
    expect(manifestName(server!, join(root, '.next/server/app/page.js.map'))).toBe('.next/server/app/page.js');

    expect(uploadArgs(browser!)).toEqual([
      'artifacts', 'upload', '--set-id', 'web-1', '--platform', 'web', '--release', 'web@1.0.0', '--git-sha', 'abc123',
      '--strip-prefix', join(root, '.next'), '--url-prefix', '/_next/', '--', ...browser!.paths,
    ]);
    const serverArgs = uploadArgs(server!, { dryRun: true, url: 'https://argus.example.com' });
    expect(serverArgs.slice(0, 8)).toEqual(['artifacts', 'upload', '--set-id', 'web-1-node', '--platform', 'node', '--url', 'https://argus.example.com']);
    expect(serverArgs).not.toContain('--url-prefix'); // empty prefix = CLI default
    expect(serverArgs).not.toContain('--ota');
    expect(serverArgs[serverArgs.indexOf('--') - 1]).toBe('--dry-run');
  });

  it('options: explicit server id, custom url prefix, maps only; equal ids are refused', () => {
    const root = nextTree();
    const [browser, server] = planNext({ projectDir: root, artifactSetId: 'w', serverArtifactSetId: 'srv', urlPrefix: '/shop/_next/', includeBundles: false });
    expect(server!.artifactSetId).toBe('srv');
    expect(browser!.urlPrefix).toBe('/shop/_next/');
    expect(browser!.files.every((f) => f.kind === 'sourcemap')).toBe(true);
    expect(() => planNext({ projectDir: root, artifactSetId: 'same', serverArtifactSetId: 'same' })).toThrow(/different artifact set ids/);
  });

  it('Turbopack output: empty maps are skipped, percent-encoded map references are followed', () => {
    // As `next build --turbopack` (15.5) writes them: a chunk that only re-exports externals has a
    // map with no mappings (the server refuses it, which failed the whole set), and an Edge chunk of
    // an `(app)` route group names its map `%28app%29` in sourceMappingURL, under another prefix.
    const empty = '{"version":3,"sources":[],"names":[],"mappings":""}';
    const root = tree({
      '.next/static/chunks/a.js': 'a',
      '.next/static/chunks/a.js.map': MAP,
      '.next/server/chunks/[root-of-the-server]__45032dd8._.js': 'module.exports=[]\n//# sourceMappingURL=%5Broot-of-the-server%5D__45032dd8._.js.map',
      '.next/server/chunks/[root-of-the-server]__45032dd8._.js.map': empty,
      '.next/server/edge/chunks/ssr/98346_app_(app)_edge-rsc_page_a3c1.js': 'x()\n//# sourceMappingURL=e660a_app_%28app%29_edge-rsc_page_a3c1.js.map',
      '.next/server/edge/chunks/ssr/e660a_app_(app)_edge-rsc_page_a3c1.js.map': MAP,
    });
    const [, server] = planNext({ projectDir: root, artifactSetId: 'w' });
    expect(names(server!, root)).toEqual(['.next/server/edge/chunks/ssr/98346_app_(app)_edge-rsc_page_a3c1.js', '.next/server/edge/chunks/ssr/e660a_app_(app)_edge-rsc_page_a3c1.js.map']);
    expect(server!.generatedFor).toEqual({ [join(root, '.next/server/edge/chunks/ssr/e660a_app_(app)_edge-rsc_page_a3c1.js.map')]: join(root, '.next/server/edge/chunks/ssr/98346_app_(app)_edge-rsc_page_a3c1.js') });
    expect(server!.warnings).toEqual(['next:server: 1 source map(s) without any mapping were skipped (nothing in them resolves a frame)']);
  });

  it('a build without server maps yields only the browser plan and says why; no maps at all is an error', () => {
    const root = tree({ '.next/static/chunks/a.js': 'a', '.next/static/chunks/a.js.map': MAP, '.next/server/app/page.js': 'e' });
    const plans = planNext({ projectDir: root, artifactSetId: 'w' });
    expect(plans.map((p) => p.label)).toEqual(['next:browser']);
    expect(plans[0]!.warnings.join('\n')).toMatch(/next:server: no source maps/);
    expect(() => planNext({ projectDir: tree({ '.next/static/chunks/a.js': 'a' }), artifactSetId: 'w' })).toThrow(/no source maps found/);
    expect(() => planNext({ projectDir: tree({}), artifactSetId: 'w' })).toThrow(/run `next build` first/);
  });
});

describe('Expo export (OTA)', () => {
  const exportTree = (metadata: object = {}) =>
    tree({
      'dist/metadata.json': JSON.stringify({
        version: 0,
        bundler: 'metro',
        fileMetadata: {
          ios: { bundle: '_expo/static/js/ios/entry-aaa111.hbc', assets: [] },
          android: { bundle: '_expo/static/js/android/entry-bbb222.hbc', assets: [] },
        },
        ...metadata,
      }),
      'dist/_expo/static/js/ios/entry-aaa111.hbc': 'ios-bytecode',
      'dist/_expo/static/js/ios/entry-aaa111.hbc.map': MAP,
      'dist/_expo/static/js/android/entry-bbb222.hbc': 'android-bytecode',
      'dist/_expo/static/js/android/entry-bbb222.hbc.map': MAP,
      'dist/assets/abc': 'png',
    });

  it('one OTA plan per platform with its own set, update id and parent set', () => {
    const root = exportTree();
    const plans = planExpoExport({
      exportDir: join(root, 'dist'),
      artifactSetIds: { ios: 'ios-ota-1', android: 'android-ota-1' },
      updateId: { ios: 'upd-ios', android: 'upd-android' },
      parentSetIds: { ios: 'ios-build-34', android: 'android-build-34' },
      runtimeVersion: '1.2.0',
      release: 'app@1.2.0+34',
    });
    expect(plans.map((p) => [p.label, p.platform, p.artifactSetId, p.ota, p.updateId, p.parentSetId])).toEqual([
      ['expo-export:ios', 'ios', 'ios-ota-1', true, 'upd-ios', 'ios-build-34'],
      ['expo-export:android', 'android', 'android-ota-1', true, 'upd-android', 'android-build-34'],
    ]);
    const ios = plans[0]!;
    expect(names(ios, root)).toEqual(['dist/_expo/static/js/ios/entry-aaa111.hbc', 'dist/_expo/static/js/ios/entry-aaa111.hbc.map']);
    expect(ios.files.map((f) => f.kind)).toEqual(['js_bundle', 'sourcemap']);
    expect(manifestName(ios, ios.paths[1]!)).toBe('entry-aaa111.hbc');
    expect(ios.warnings).toEqual([]);
    expect(uploadArgs(ios)).toEqual([
      'artifacts', 'upload', '--set-id', 'ios-ota-1', '--platform', 'ios', '--release', 'app@1.2.0+34', '--runtime-version', '1.2.0',
      '--ota', '--update-id', 'upd-ios', '--parent-set-id', 'ios-build-34', '--strip-prefix', join(root, 'dist/_expo/static/js/ios'), '--', ...ios.paths,
    ]);
  });

  it('reads the update id from metadata.json when it carries one; warns when there is none', () => {
    const withIds = exportTree({ fileMetadata: { ios: { bundle: '_expo/static/js/ios/entry-aaa111.hbc', updateId: 'meta-ios' }, android: { bundle: '_expo/static/js/android/entry-bbb222.hbc' } }, id: 'meta-group' });
    const plans = planExpoExport({ exportDir: join(withIds, 'dist'), artifactSetIds: { ios: 'i', android: 'a' } });
    expect(plans.map((p) => p.updateId)).toEqual(['meta-ios', 'meta-group']);
    const none = planExpoExport({ exportDir: join(exportTree(), 'dist'), artifactSetIds: { ios: 'i' } });
    expect(none.map((p) => p.label)).toEqual(['expo-export:ios']); // only platforms that have an id
    expect(none[0]!.updateId).toBeUndefined();
    expect(none[0]!.warnings.join('\n')).toMatch(/no update id/);
    expect(none[0]!.warnings.join('\n')).toMatch(/no parent set id/);
    expect(uploadArgs(none[0]!)).toContain('--ota');
    expect(uploadArgs(none[0]!)).not.toContain('--update-id');
  });

  it('refuses mixed-up input: same id for both platforms, missing map, missing metadata, path escape', () => {
    const root = exportTree();
    expect(() => planExpoExport({ exportDir: join(root, 'dist'), artifactSetIds: { ios: 'same', android: 'same' } })).toThrow(/different artifact set ids/);
    expect(() => planExpoExport({ exportDir: join(root, 'dist'), artifactSetIds: {} })).toThrow(/no platform to upload/);
    expect(() => planExpoExport({ exportDir: join(root, 'nope'), artifactSetIds: { ios: 'i' } })).toThrow(/metadata.json not found/);
    const noMap = tree({ 'dist/metadata.json': JSON.stringify({ fileMetadata: { ios: { bundle: 'b.hbc' } } }), 'dist/b.hbc': 'x' });
    expect(() => planExpoExport({ exportDir: join(noMap, 'dist'), artifactSetIds: { ios: 'i' } })).toThrow(/--dump-sourcemap/);
    const escape = tree({ 'dist/metadata.json': JSON.stringify({ fileMetadata: { ios: { bundle: '../secret.js' } } }), 'secret.js': 'x', 'secret.js.map': MAP });
    expect(() => planExpoExport({ exportDir: join(escape, 'dist'), artifactSetIds: { ios: 'i' } })).toThrow(/escapes the export directory/);
  });
});

describe('native builds', () => {
  it('iOS: every .dSYM bundle (as a directory) plus the embedded bundle and its map', () => {
    const root = tree({
      'build/App.xcarchive/dSYMs/App.app.dSYM/Contents/Info.plist': '<plist/>',
      'build/App.xcarchive/dSYMs/App.app.dSYM/Contents/Resources/DWARF/App': 'macho',
      'build/App.xcarchive/dSYMs/hermes.framework.dSYM/Contents/Resources/DWARF/hermes': 'macho',
      'build/App.xcarchive/Products/Applications/App.app/main.jsbundle': 'bytecode',
      'build/maps/main.jsbundle.map': MAP,
      'build/maps/main.jsbundle': 'bytecode',
    });
    const plan = planNative({ platform: 'ios', artifactSetId: 'ios-build-34', searchPaths: [join(root, 'build')], nativeRelease: '1.2.0', nativeBuild: '34' });
    expect(plan.paths.map((p) => p.slice(root.length + 1))).toEqual([
      'build/App.xcarchive/dSYMs/App.app.dSYM',
      'build/App.xcarchive/dSYMs/hermes.framework.dSYM',
      'build/maps/main.jsbundle',
      'build/maps/main.jsbundle.map',
    ]);
    expect(plan.files.map((f) => f.kind).sort()).toEqual(['dsym', 'dsym', 'js_bundle', 'sourcemap']);
    expect(manifestName(plan, join(root, 'build/maps/main.jsbundle.map'))).toBe('main.jsbundle');
    expect(plan.warnings).toEqual([]);
    const args = uploadArgs(plan);
    expect(args.slice(0, 10)).toEqual(['artifacts', 'upload', '--set-id', 'ios-build-34', '--platform', 'ios', '--native-release', '1.2.0', '--native-build', '34']);
    for (const flag of ['--ota', '--strip-prefix', '--url-prefix', '--update-id', '--parent-set-id']) expect(args).not.toContain(flag);
  });

  it('Android: mapping.txt + index.android.bundle(.map); .so only on request; ambiguous mappings refused', () => {
    const root = tree({
      'app/build/outputs/mapping/release/mapping.txt': '# compiler: R8',
      'app/build/outputs/mapping/release/usage.txt': 'x',
      'app/build/generated/sourcemaps/react/release/index.android.bundle.map': MAP,
      'app/build/generated/assets/createBundleReleaseJsAndAssets/index.android.bundle': 'bytecode',
      'app/build/intermediates/merged_native_libs/release/out/lib/arm64-v8a/libapp.so': 'elf',
      'app/build/intermediates/merged_native_libs/release/out/lib/x86_64/libapp.so': 'elf',
    });
    const dir = join(root, 'app/build');
    const bundle = join(dir, 'generated/assets/createBundleReleaseJsAndAssets/index.android.bundle');
    const plan = planNative({ platform: 'android', artifactSetId: 'android-build-34', searchPaths: [dir], bundle });
    expect(plan.files.map((f) => [f.kind, f.path.slice(dir.length + 1)])).toEqual([
      ['js_bundle', 'generated/assets/createBundleReleaseJsAndAssets/index.android.bundle'],
      ['sourcemap', 'generated/sourcemaps/react/release/index.android.bundle.map'],
      ['proguard', 'outputs/mapping/release/mapping.txt'],
    ]);
    expect(manifestName(plan, plan.files[1]!.path)).toBe('index.android.bundle');
    const withLibs = planNative({ platform: 'android', artifactSetId: 'a', searchPaths: [dir], includeNativeLibs: true });
    // Emulator-only ABIs are left out, and the plan says so (docs/adr/0034 §3).
    expect(withLibs.files.filter((f) => f.kind === 'elf').map((f) => f.path.slice(dir.length + 1))).toEqual(['intermediates/merged_native_libs/release/out/lib/arm64-v8a/libapp.so']);
    expect(withLibs.warnings.join('\n')).toMatch(/1 native library of emulator-only ABIs \(x86_64\) not uploaded/);
    const withEmulators = planNative({ platform: 'android', artifactSetId: 'a', searchPaths: [dir], includeNativeLibs: true, includeEmulatorAbis: true });
    expect(withEmulators.files.filter((f) => f.kind === 'elf')).toHaveLength(2);
    // Without --bundle the map is still uploaded and the missing pieces are named.
    const mapOnly = planNative({ platform: 'android', artifactSetId: 'a', searchPaths: [dir] });
    expect(mapOnly.files.map((f) => f.kind)).toEqual(['sourcemap', 'proguard']);
    const two = tree({ 'build/outputs/mapping/release/mapping.txt': 'a', 'build/outputs/mapping/staging/mapping.txt': 'b' });
    expect(() => planNative({ platform: 'android', artifactSetId: 'a', searchPaths: [join(two, 'build')] })).toThrow(/several mapping.txt/);
  });

  it('says what is missing instead of uploading a silently incomplete set', () => {
    const root = tree({ 'out/index.android.bundle.map': MAP });
    const plan = planNative({ platform: 'android', artifactSetId: 'a', searchPaths: [join(root, 'out')] });
    expect(plan.warnings.join('\n')).toMatch(/no mapping.txt found/);
    const ios = planNative({ platform: 'ios', artifactSetId: 'a', searchPaths: [join(root, 'out')] });
    expect(ios.warnings.join('\n')).toMatch(/no .dSYM found/);
    expect(() => planNative({ platform: 'ios', artifactSetId: 'a', searchPaths: [tree({ 'x/readme.md': '' })] })).toThrow(/nothing to upload/);
    expect(() => planNative({ platform: 'ios', artifactSetId: 'a', searchPaths: ['/definitely/not/here'] })).toThrow(/does not exist/);
  });
});

describe('generic files and the CLI', () => {
  it('planFiles pairs maps with their generated files', () => {
    const root = tree({ 'dist/app.js': 'a', 'dist/app.js.map': MAP, 'dist/index.html': '<html>' });
    const plan = planFiles({ artifactSetId: 'web-1', platform: 'web', paths: [join(root, 'dist')], stripPrefix: join(root, 'dist'), urlPrefix: '/' });
    expect(names(plan, root)).toEqual(['dist/app.js', 'dist/app.js.map']);
    expect(manifestName(plan, join(root, 'dist/app.js.map'))).toBe('/app.js');
  });

  it('parseArgs handles values, =, booleans and repeated --dir', () => {
    expect(parseArgs(['upload', 'ios', '--set-id', 'a', '--dir=x', '--dir', 'y', '--dry-run'])).toEqual({
      positionals: ['upload', 'ios'],
      rest: [],
      flags: { 'set-id': 'a', 'dry-run': true },
      multi: { dir: ['x', 'y'] },
    });
    expect(parseArgs(['eas-update', '--platform', 'ios', '--', '--branch', 'main', '--dir', 'x']).rest).toEqual(['--branch', 'main', '--dir', 'x']);
    expect(() => parseArgs(['--set-id'])).toThrow(/missing value/);
  });

  it('collect prints the per-set file list and the exact argus command; --json is machine readable', async () => {
    const root = nextTree();
    const out: string[] = [];
    expect(await main(['collect', 'next', '--set-id', 'web-1', '--release', 'web@1'], { cwd: root, env: {}, out: (t) => out.push(t), err: () => {} })).toBe(0);
    const text = out.join('\n');
    expect(text).toContain('next:browser  set=web-1  platform=web');
    expect(text).toContain('next:server  set=web-1-node  platform=node');
    expect(text).toMatch(/sourcemap\s+\d+\s+\.next\/static\/chunks\/app-123\.js\.map\s+→ \/_next\/static\/chunks\/app-123\.js/);
    expect(text).toContain('$ argus artifacts upload --set-id web-1 --platform web --release web@1 --strip-prefix .next --url-prefix /_next/ -- .next/static/chunks/app-123.js');
    out.length = 0;
    await main(['collect', 'next', '--json'], { cwd: root, env: { ARGUS_ARTIFACT_SET_ID: 'from-env' }, out: (t) => out.push(t), err: () => {} });
    const json = JSON.parse(out.join('')) as { artifactSetId: string; args: string[] }[];
    expect(json.map((p) => p.artifactSetId)).toEqual(['from-env', 'from-env-node']);
    expect(json[0]!.args.slice(0, 2)).toEqual(['artifacts', 'upload']);
  });

  it('upload shells out once per set with the key in the environment only, and stops at the first failure', async () => {
    const root = nextTree();
    const calls: { bin: string; args: string[]; key: string | undefined }[] = [];
    const exec = async (bin: string, args: string[], o: { env: Record<string, string | undefined> }) => (calls.push({ bin, args, key: o.env.ARGUS_UPLOAD_KEY }), 0);
    const io = { cwd: root, env: { ARGUS_UPLOAD_KEY: 'uk_secret', ARGUS_BIN: '/opt/argus' }, out: () => {}, err: () => {}, exec };
    expect(await main(['upload', 'next', '--set-id', 'web-1', '--delete-maps'], io)).toBe(0);
    expect(calls.map((c) => [c.bin, c.args[3], c.args[5], c.key])).toEqual([
      ['/opt/argus', 'web-1', 'web', 'uk_secret'],
      ['/opt/argus', 'web-1-node', 'node', 'uk_secret'],
    ]);
    expect(calls.flatMap((c) => c.args).join(' ')).not.toContain('uk_secret');
    // Browser maps are removed from the deployable output only after everything uploaded; server maps stay.
    expect(existsSync(join(root, '.next/static/chunks/app-123.js.map'))).toBe(false);
    expect(existsSync(join(root, '.next/static/chunks/app-123.js'))).toBe(true);
    expect(existsSync(join(root, '.next/server/app/page.js.map'))).toBe(true);

    const root2 = nextTree();
    const failing: string[] = [];
    const code = await main(['upload', 'next', '--set-id', 'web-1', '--delete-maps'], { ...io, cwd: root2, exec: async (_b, args) => (failing.push(args[3]!), 3) });
    expect(code).toBe(3);
    expect(failing).toEqual(['web-1']); // the second set is not attempted
    expect(existsSync(join(root2, '.next/static/chunks/app-123.js.map'))).toBe(true);
  });

  it('upload refuses to run without an upload key; --print and --dry-run need none', async () => {
    const root = nextTree();
    const err: string[] = [];
    const out: string[] = [];
    const exec = async () => 0;
    expect(await main(['upload', 'next', '--set-id', 'w'], { cwd: root, env: {}, out: () => {}, err: (t) => err.push(t), exec })).toBe(2);
    expect(err.join('\n')).toMatch(/ARGUS_UPLOAD_KEY is not set/);
    expect(await main(['upload', 'next', '--set-id', 'w', '--print'], { cwd: root, env: {}, out: (t) => out.push(t), err: () => {}, exec })).toBe(0);
    expect(out).toHaveLength(2);
    const results = await runUploads(planNext({ projectDir: root, artifactSetId: 'w' }), { dryRun: true, env: {}, exec: async (_b, args) => (args.includes('--dry-run') ? 0 : 9), log: () => {} });
    expect(results.map((r) => r.code)).toEqual([0, 0]);
  });

  it('expo-export and native targets map their flags', async () => {
    const root = tree({
      'dist/metadata.json': JSON.stringify({ fileMetadata: { ios: { bundle: 'ios/entry.hbc' }, android: { bundle: 'android/entry.hbc' } } }),
      'dist/ios/entry.hbc': 'x',
      'dist/ios/entry.hbc.map': MAP,
      'dist/android/entry.hbc': 'y',
      'dist/android/entry.hbc.map': MAP,
      'android/app/build/outputs/mapping/release/mapping.txt': 'r8',
    });
    const out: string[] = [];
    const io = { cwd: root, env: {}, out: (t: string) => out.push(t), err: (t: string) => out.push(t) };
    expect(
      await main(
        ['upload', 'expo-export', '--print', '--ios-set-id', 'i-ota', '--android-set-id', 'a-ota', '--ios-update-id', 'u-i', '--android-update-id', 'u-a', '--ios-parent-set-id', 'i-build', '--android-parent-set-id', 'a-build', '--runtime-version', '1.2.0'],
        io,
      ),
    ).toBe(0);
    expect(out).toEqual([
      'argus artifacts upload --set-id i-ota --platform ios --runtime-version 1.2.0 --ota --update-id u-i --parent-set-id i-build --strip-prefix dist/ios -- dist/ios/entry.hbc dist/ios/entry.hbc.map',
      'argus artifacts upload --set-id a-ota --platform android --runtime-version 1.2.0 --ota --update-id u-a --parent-set-id a-build --strip-prefix dist/android -- dist/android/entry.hbc dist/android/entry.hbc.map',
    ]);
    out.length = 0;
    expect(await main(['upload', 'android', '--print', '--set-id', 'a-build', '--dir', 'android/app/build', '--native-build', '34'], io)).toBe(0);
    expect(out.at(-1)).toBe('argus artifacts upload --set-id a-build --platform android --native-build 34 -- android/app/build/outputs/mapping/release/mapping.txt');
    out.length = 0;
    expect(await main(['upload', 'expo-export', '--print', '--set-id', 'x', '--parent-set-id', 'p'], io)).toBe(2);
    expect(await main(['collect', 'nope'], io)).toBe(2);
    expect(await main([], io)).toBe(2);
    expect(await main(['new-id', '--prefix', 'ios-1.2.0'], io)).toBe(0);
    expect(out.at(-1)).toMatch(/^ios-1\.2\.0-[0-9a-f]{32}$/);
  });
});
