import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { main } from '../src/cli';
import { buildManifest } from '../src/http-upload';
import { easBuildHook, easUpdate, gradleHook, parseEasUpdateJson, readRecord, uploadPolicy, xcodeHook, type HookIo, type PlistIo } from '../src/mobile';
import { elfInfo, machoUuids } from '../src/native-ids';
import { planNativeFiles } from '../src/collect';
import { fakeServer } from './fake-server';
import { MAP, cleanup, tree } from './util';

const REPO = resolve(__dirname, '../../..');
const DWARF = join(REPO, 'fixtures/native/fixture.dwarf');
const DWARF_UUID = 'df0b2850be16351f9095e4457a8fbebd'; // fixtures/native/expected.json (dwarfdump --uuid)

/** A minimal little-endian ELF64 shared object: section headers, a GNU build-id note, optionally .symtab. */
function elf(buildId: Buffer | undefined, opts: { symtab?: boolean; machine?: number } = {}): Buffer {
  const names = ['', '.shstrtab', '.note.gnu.build-id', ...(opts.symtab ? ['.symtab'] : [])];
  const strtab = Buffer.from(`${names.join('\0')}\0`, 'latin1');
  const nameOff = (n: string): number => strtab.indexOf(Buffer.from(`${n}\0`, 'latin1'), n === '' ? 0 : 1);
  const note = buildId ? Buffer.concat([Buffer.from([4, 0, 0, 0]), u32(buildId.length), u32(3), Buffer.from('GNU\0', 'latin1'), buildId, Buffer.alloc((4 - (buildId.length % 4)) % 4)]) : Buffer.alloc(0);
  const symtab = opts.symtab ? Buffer.alloc(24) : Buffer.alloc(0);
  const dataStart = 64;
  const strOff = dataStart;
  const noteOff = strOff + strtab.length;
  const symOff = noteOff + note.length;
  const shoff = symOff + symtab.length;
  const sections = [
    shdr(0, 0, 0, 0),
    shdr(nameOff('.shstrtab'), 3, strOff, strtab.length),
    shdr(nameOff('.note.gnu.build-id'), 7, noteOff, note.length),
    ...(opts.symtab ? [shdr(nameOff('.symtab'), 2, symOff, symtab.length)] : []),
  ];
  const h = Buffer.alloc(64);
  h.writeUInt32BE(0x7f454c46, 0);
  h[4] = 2;
  h[5] = 1;
  h[6] = 1;
  h.writeUInt16LE(3, 16);
  h.writeUInt16LE(opts.machine ?? 183, 18);
  h.writeBigUInt64LE(BigInt(shoff), 40);
  h.writeUInt16LE(64, 52);
  h.writeUInt16LE(64, 58);
  h.writeUInt16LE(sections.length, 60);
  h.writeUInt16LE(1, 62);
  return Buffer.concat([h, strtab, note, symtab, ...sections]);
}
function u32(n: number): Buffer {
  const b = Buffer.alloc(4);
  b.writeUInt32LE(n);
  return b;
}
function shdr(name: number, type: number, offset: number, size: number): Buffer {
  const b = Buffer.alloc(64);
  b.writeUInt32LE(name, 0);
  b.writeUInt32LE(type, 4);
  b.writeBigUInt64LE(BigInt(offset), 24);
  b.writeBigUInt64LE(BigInt(size), 32);
  return b;
}

function write(root: string, rel: string, content: string | Buffer): string {
  const p = join(root, rel);
  mkdirSync(dirname(p), { recursive: true });
  writeFileSync(p, content);
  return p;
}

/** Info.plist as a JSON file: what the hook reads and writes through `plutil`. */
const jsonPlist: PlistIo = {
  get: (file, key) => (JSON.parse(readFileSync(file, 'utf8')) as Record<string, string>)[key],
  set: (file, key, value) => writeFileSync(file, JSON.stringify({ ...JSON.parse(readFileSync(file, 'utf8')), [key]: value })),
};

function xcodeTree(): { root: string; env: Record<string, string> } {
  const root = tree({ 'package.json': '{}' });
  const build = join(root, 'ios/build/Build/Products/Release-iphonesimulator');
  write(build, 'App.app/Info.plist', JSON.stringify({ CFBundleShortVersionString: '1.2.0', CFBundleVersion: '34', CFBundleIdentifier: 'dev.example.app' }));
  write(build, 'App.app/main.jsbundle', 'hbc');
  mkdirSync(join(build, 'App.app.dSYM/Contents/Resources/DWARF'), { recursive: true });
  copyFileSync(DWARF, join(build, 'App.app.dSYM/Contents/Resources/DWARF/App'));
  const derived = join(root, 'ios/build/Intermediates/App.build/DerivedSources');
  write(derived, 'main.jsbundle.map', MAP.replace('"a.ts"', '"App.tsx"').replace('{', '{"x_facebook_sources":[],'));
  return {
    root,
    env: {
      CONFIGURATION: 'Release',
      TARGET_BUILD_DIR: build,
      INFOPLIST_PATH: 'App.app/Info.plist',
      UNLOCALIZED_RESOURCES_FOLDER_PATH: 'App.app',
      PROJECT_DIR: join(root, 'ios'),
      DWARF_DSYM_FOLDER_PATH: build,
      DWARF_DSYM_FILE_NAME: 'App.app.dSYM',
      DERIVED_FILE_DIR: derived,
    },
  };
}

describe('native ids', () => {
  afterEach(cleanup);

  it('reads the dSYM UUID exactly as dwarfdump / the server report it', () => {
    expect(machoUuids(DWARF)).toEqual([{ debugId: DWARF_UUID, arch: 'arm64' }]);
    const root = tree({ 'not-macho': 'hello world, definitely not mach-o' });
    expect(machoUuids(join(root, 'not-macho'))).toEqual([]);
  });

  it('reads the GNU build id as hex of the raw bytes (what tombstones print), and whether the library is stripped', () => {
    const root = tree({});
    const id = Buffer.from('0123456789abcdef0011223344556677deadbeef', 'hex');
    const full = write(root, 'a/libfull.so', elf(id, { symtab: true }));
    const stripped = write(root, 'a/libstripped.so', elf(id));
    const none = write(root, 'a/libnone.so', elf(undefined));
    expect(elfInfo(full)).toEqual({ buildId: '0123456789abcdef0011223344556677deadbeef', arch: 'arm64', hasDebugInfo: false, hasSymtab: true });
    expect(elfInfo(stripped)?.hasSymtab).toBe(false);
    expect(elfInfo(none)?.buildId).toBeUndefined();
    expect(elfInfo(DWARF)).toBeUndefined();
  });

  it('native files go over HTTP: dSYM UUIDs declared, ELF ids left to the server, short names', async () => {
    const root = tree({ 'mapping.txt': 'com.a.B -> a.b:\n' });
    mkdirSync(join(root, 'x/App.app.dSYM/Contents/Resources/DWARF'), { recursive: true });
    copyFileSync(DWARF, join(root, 'x/App.app.dSYM/Contents/Resources/DWARF/App'));
    write(root, 'lib/arm64-v8a/libapp.so', elf(Buffer.alloc(20, 7), { symtab: true }));
    write(root, 'lib/x86_64/libapp.so', elf(Buffer.alloc(20, 8), { symtab: true, machine: 62 }));
    const plan = planNativeFiles({ platform: 'android', artifactSetId: 'a-1', files: [join(root, 'mapping.txt'), join(root, 'lib/arm64-v8a/libapp.so'), join(root, 'lib/x86_64/libapp.so')] });
    const { manifest } = await buildManifest(plan);
    expect(manifest.files).toEqual([
      expect.objectContaining({ kind: 'elf', name: 'arm64-v8a/libapp.so' }),
      expect.objectContaining({ kind: 'proguard', name: 'mapping.txt' }),
      expect.objectContaining({ kind: 'elf', name: 'x86_64/libapp.so' }),
    ]);
    expect((manifest.files as { debug_ids?: unknown }[]).every((f) => f.debug_ids === undefined)).toBe(true);
    const ios = planNativeFiles({ platform: 'ios', artifactSetId: 'i-1', files: [join(root, 'x/App.app.dSYM')] });
    const m2 = await buildManifest(ios);
    expect(m2.manifest.files).toEqual([expect.objectContaining({ kind: 'dsym', name: 'App.app.dSYM/Contents/Resources/DWARF/App', debug_ids: [{ debug_id: DWARF_UUID, arch: 'arm64' }] })]);
  });
});

describe('Xcode phase', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
    cleanup();
  });

  it('gives the build a fresh id in the BUILT Info.plist and uploads dSYM + map + bundle under it', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const { root, env } = xcodeTree();
    const log: string[] = [];
    const code = await xcodeHook({ env: { ...env, ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' }, log: (l) => log.push(l), plist: jsonPlist });
    expect(code).toBe(0);
    const info = JSON.parse(readFileSync(join(env.TARGET_BUILD_DIR, env.INFOPLIST_PATH), 'utf8')) as Record<string, string>;
    expect(info.ArgusArtifactSetId).toMatch(/^ios-1\.2\.0-34-[0-9a-f]{32}$/);
    const set = srv.sets.get(info.ArgusArtifactSetId)!;
    expect(set.ready).toBe(true);
    expect(set.manifest.release).toBe('dev.example.app@1.2.0+34');
    expect(set.manifest.files.map((f) => [f.kind, f.name, f.bundle_name])).toEqual([
      ['dsym', 'App.app.dSYM/Contents/Resources/DWARF/App', undefined],
      ['js_bundle', 'main.jsbundle', undefined],
      ['hermes_sourcemap', 'main.jsbundle.map', 'main.jsbundle'],
    ]);
    const rec = readRecord(root, 'ios')!;
    expect(rec).toMatchObject({ status: 'uploaded', artifact_set_id: info.ArgusArtifactSetId, source: 'xcode' });
    expect(rec.debug_ids).toEqual([{ name: 'App.app.dSYM/Contents/Resources/DWARF/App', kind: 'dsym', debug_id: DWARF_UUID, arch: 'arm64' }]);
    expect(log.join('\n')).toContain(`debug id ${DWARF_UUID} (arm64)`);
    expect(readFileSync(join(root, '.argus/.gitignore'), 'utf8')).toBe('*\n');

    // A second build gets a new id (an artifact set is immutable and belongs to one build).
    // Same build directory, incremental build: the built plist still has the id written last time.
    await xcodeHook({ env: { ...env, ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' }, log: () => {}, plist: jsonPlist });
    expect(srv.sets.size).toBe(2);
    expect(JSON.parse(readFileSync(join(env.TARGET_BUILD_DIR, env.INFOPLIST_PATH), 'utf8')).ArgusArtifactSetId).not.toBe(info.ArgusArtifactSetId);

    // An id the app config baked into the SOURCE Info.plist is used as is.
    write(root, 'ios/App/Info.plist', JSON.stringify({ ArgusArtifactSetId: 'ios-baked-1' }));
    await xcodeHook({ env: { ...env, INFOPLIST_FILE: 'App/Info.plist', ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' }, log: () => {}, plist: jsonPlist });
    expect(srv.sets.has('ios-baked-1')).toBe(true);
  });

  it('missing credentials: one warning, the build continues; required: the build fails; Debug and off do nothing', async () => {
    const { root, env } = xcodeTree();
    const log: string[] = [];
    expect(await xcodeHook({ env, log: (l) => log.push(l), plist: jsonPlist })).toBe(0);
    const warnings = log.filter((l) => l.startsWith('warning: '));
    expect(warnings).toHaveLength(1);
    expect(warnings[0]).toMatch(/NOT uploaded: ARGUS_URL and ARGUS_UPLOAD_KEY are not set/);
    expect(readRecord(root, 'ios')).toMatchObject({ status: 'skipped' });
    // The id is still written, so the build can be symbolicated by a later upload.
    expect(JSON.parse(readFileSync(join(env.TARGET_BUILD_DIR, env.INFOPLIST_PATH), 'utf8')).ArgusArtifactSetId).toBe(readRecord(root, 'ios')!.artifact_set_id);

    const strict: string[] = [];
    expect(await xcodeHook({ env: { ...env, ARGUS_SYMBOL_UPLOAD: 'required' }, log: (l) => strict.push(l), plist: jsonPlist })).toBe(1);
    expect(strict.some((l) => l.startsWith('error: [argus] symbols of this ios build were NOT uploaded'))).toBe(true);
    expect(await xcodeHook({ env, log: () => {}, plist: jsonPlist }, 'required')).toBe(1);
    expect(await xcodeHook({ env: { ...env, ARGUS_SYMBOL_UPLOAD: 'auto' }, log: () => {}, plist: jsonPlist }, 'required')).toBe(0);

    const quiet: string[] = [];
    expect(await xcodeHook({ env: { ...env, CONFIGURATION: 'Debug', ARGUS_SYMBOL_UPLOAD: 'required' }, log: (l) => quiet.push(l), plist: jsonPlist })).toBe(0);
    expect(quiet.join()).toMatch(/Release builds only/);
    expect(await xcodeHook({ env: { ...env, ARGUS_SYMBOL_UPLOAD: 'off' }, log: () => {}, plist: jsonPlist })).toBe(0);
    expect(uploadPolicy({ ARGUS_SYMBOL_UPLOAD: 'strict' })).toBe('required');
  });

  it('a failed upload is never silent: warned and recorded (auto), fails the build (required)', async () => {
    const srv = fakeServer({ down: true });
    const url = await srv.start();
    stop = srv.stop;
    const { root, env } = xcodeTree();
    const log: string[] = [];
    expect(await xcodeHook({ env: { ...env, ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' }, log: (l) => log.push(l), plist: jsonPlist })).toBe(0);
    expect(log.some((l) => /^warning: \[argus\] symbol upload FAILED/.test(l))).toBe(true);
    expect(readRecord(root, 'ios')).toMatchObject({ status: 'failed', reason: expect.stringMatching(/HTTP 503/) });
    expect(await xcodeHook({ env: { ...env, ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test', ARGUS_SYMBOL_UPLOAD: 'required' }, log: () => {}, plist: jsonPlist })).toBe(1);
  });

  it('an id given in the environment wins and is written into the built plist; a missing map is reported', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const { env } = xcodeTree();
    const log: string[] = [];
    const code = await xcodeHook({ env: { ...env, DERIVED_FILE_DIR: '/nonexistent', ARGUS_ARTIFACT_SET_ID_IOS: 'ios-given-1', ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' }, log: (l) => log.push(l), plist: jsonPlist });
    expect(code).toBe(0);
    expect(JSON.parse(readFileSync(join(env.TARGET_BUILD_DIR, env.INFOPLIST_PATH), 'utf8')).ArgusArtifactSetId).toBe('ios-given-1');
    expect(log.some((l) => l.startsWith('warning: [argus] no JS source map'))).toBe(true);
    expect(srv.sets.get('ios-given-1')!.manifest.files.map((f) => f.kind)).toEqual(['dsym']);
  });
});

function gradleTree(): { root: string; appDir: string; idFile: string } {
  const root = tree({ 'package.json': '{}' });
  const appDir = join(root, 'android/app');
  const b = join(appDir, 'build');
  write(b, 'outputs/mapping/release/mapping.txt', 'com.a.B -> a.b:\n    void x() -> a\n');
  write(b, 'outputs/mapping/debug/mapping.txt', 'com.other -> b:\n');
  write(b, 'generated/sourcemaps/react/release/index.android.bundle.map', MAP);
  write(b, 'generated/assets/createBundleReleaseJsAndAssets/index.android.bundle', 'hbc');
  write(b, 'intermediates/merged_native_libs/release/mergeReleaseNativeLibs/out/lib/arm64-v8a/libapp.so', elf(Buffer.alloc(20, 1), { symtab: true }));
  write(b, 'intermediates/merged_native_libs/release/mergeReleaseNativeLibs/out/lib/arm64-v8a/libreactnative.so', elf(Buffer.alloc(20, 2)));
  // Emulator-only ABIs, with symbols: left out unless asked for (docs/adr/0034 §3).
  write(b, 'intermediates/merged_native_libs/release/mergeReleaseNativeLibs/out/lib/x86/libapp.so', elf(Buffer.alloc(20, 3), { symtab: true }));
  write(b, 'intermediates/merged_native_libs/release/mergeReleaseNativeLibs/out/lib/x86_64/libapp.so', elf(Buffer.alloc(20, 4), { symtab: true }));
  const idFile = write(b, 'argus/release/artifact-set-id.txt', 'android-1.2.0-34-0123456789abcdef0123456789abcdef');
  return { root, appDir, idFile };
}

describe('Gradle task', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
    cleanup();
  });

  it('uploads exactly this variant: mapping, Hermes map + bundle, unstripped libraries, under the id merged into the manifest', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const { root, appDir, idFile } = gradleTree();
    const log: string[] = [];
    const code = await main(['gradle', '--app-dir', appDir, '--variant', 'release', '--id-file', idFile, '--version-name', '1.2.0', '--version-code', '34', '--application-id', 'dev.example.app'], {
      env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' },
      out: (l) => log.push(l),
      err: (l) => log.push(l),
    });
    expect(code).toBe(0);
    const set = srv.sets.get('android-1.2.0-34-0123456789abcdef0123456789abcdef')!;
    expect(set.ready).toBe(true);
    expect(set.manifest.release).toBe('dev.example.app@1.2.0+34');
    expect(set.manifest.files.map((f) => `${f.kind}:${f.name}`)).toEqual(['elf:arm64-v8a/libapp.so', 'js_bundle:index.android.bundle', 'sourcemap:index.android.bundle.map', 'proguard:mapping.txt']);
    expect(log.join('\n')).toMatch(/1 stripped native library not uploaded/);
    expect(log.join('\n')).toMatch(/2 native libraries of emulator-only ABIs \(x86, x86_64, [0-9.]+ MB\) not uploaded/);
    expect(readRecord(root, 'android')).toMatchObject({ status: 'uploaded', variant: 'release' });
  });

  it('uploads the emulator ABIs too when asked (flag or ARGUS_EMULATOR_ABIS=include)', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const { appDir, idFile } = gradleTree();
    const run = (args: string[], env: Record<string, string>) => main(['gradle', '--app-dir', appDir, '--variant', 'release', '--id-file', idFile, ...args], {
      env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test', ...env },
      out: () => {},
      err: () => {},
    });
    expect(await run(['--include-emulator-abis'], {})).toBe(0);
    const names = srv.sets.get('android-1.2.0-34-0123456789abcdef0123456789abcdef')!.manifest.files.map((f) => f.name);
    expect(names).toEqual(expect.arrayContaining(['arm64-v8a/libapp.so', 'x86/libapp.so', 'x86_64/libapp.so']));
    const { appDir: other, idFile: otherId } = gradleTree();
    writeFileSync(otherId, 'android-1.2.0-35-0123456789abcdef0123456789abcdef');
    expect(await main(['gradle', '--app-dir', other, '--variant', 'release', '--id-file', otherId], {
      env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test', ARGUS_EMULATOR_ABIS: 'include' },
      out: () => {},
      err: () => {},
    })).toBe(0);
    expect(srv.sets.get('android-1.2.0-35-0123456789abcdef0123456789abcdef')!.manifest.files.map((f) => f.name)).toContain('x86_64/libapp.so');
  });

  it('missing id file or credentials: warning and success (auto), failure (required)', async () => {
    const { appDir, idFile } = gradleTree();
    const io = (env: Record<string, string>, log: string[] = []): HookIo => ({ env, log: (l) => log.push(l) });
    expect(await gradleHook({ appDir, variant: 'release', idFile: '/nonexistent' }, io({}))).toBe(0);
    expect(await gradleHook({ appDir, variant: 'release', idFile: '/nonexistent', policy: 'required' }, io({}))).toBe(1);
    const log: string[] = [];
    expect(await gradleHook({ appDir, variant: 'release', idFile }, io({}, log))).toBe(0);
    expect(log.filter((l) => /NOT uploaded/.test(l))).toHaveLength(1);
    expect(await gradleHook({ appDir, variant: 'release', idFile, policy: 'required' }, io({}))).toBe(1);
  });
});

describe('EAS', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
    cleanup();
  });

  it('eas-build-on-success: confirms the set the build step uploaded, retries when that step failed', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const { root, appDir, idFile } = gradleTree();
    // The Gradle step ran without credentials (as when an EAS variable is missing in the build's environment).
    await gradleHook({ appDir, variant: 'release', idFile }, { env: {}, log: () => {} });
    expect(readRecord(root, 'android')!.status).toBe('skipped');
    const env = { EAS_BUILD: 'true', EAS_BUILD_PLATFORM: 'android', EAS_BUILD_ID: 'b-1', ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' };
    const log: string[] = [];
    expect(await main(['eas-build-hook'], { cwd: root, env, out: (l) => log.push(l), err: (l) => log.push(l) })).toBe(0);
    expect(log.join('\n')).toMatch(/not ready on the server \(missing\); uploading from the build output again/);
    expect(srv.sets.get('android-1.2.0-34-0123456789abcdef0123456789abcdef')!.ready).toBe(true);
    expect(readRecord(root, 'android')).toMatchObject({ status: 'uploaded', eas_build_id: 'b-1' });

    const second: string[] = [];
    expect(await easBuildHook({ env, log: (l) => second.push(l) }, root)).toBe(0);
    expect(second.join('\n')).toMatch(/is ready on/);
    expect(srv.requests.filter((r) => r.startsWith('PUT')).length).toBe(4);

    // No record at all: the native build step never ran.
    const empty = tree({});
    const none: string[] = [];
    expect(await easBuildHook({ env: { ...env, ARGUS_SYMBOL_UPLOAD: 'required' }, log: (l) => none.push(l) }, empty)).toBe(1);
    expect(none.join()).toMatch(/native build step did not run/);
  });

  it('eas-update: exports with fresh ids, publishes those bytes, uploads the maps under the update ids', async () => {
    const srv = fakeServer();
    const url = await srv.start();
    stop = srv.stop;
    const root = tree({ 'package.json': '{}' });
    const calls: { argv: string[]; ids: (string | undefined)[] }[] = [];
    const exec = async (argv: string[], opts: { cwd: string; env: Record<string, string | undefined> }): Promise<{ code: number; stdout: string }> => {
      calls.push({ argv, ids: [opts.env.ARGUS_ARTIFACT_SET_ID_IOS, opts.env.ARGUS_ARTIFACT_SET_ID_ANDROID] });
      if (argv.includes('export')) {
        const out = argv[argv.indexOf('--output-dir') + 1]!;
        write(out, 'metadata.json', JSON.stringify({ fileMetadata: { ios: { bundle: '_expo/static/js/ios/entry-1.hbc' }, android: { bundle: '_expo/static/js/android/entry-2.hbc' } } }));
        for (const p of ['ios/entry-1.hbc', 'android/entry-2.hbc']) {
          write(out, `_expo/static/js/${p}`, 'hbc');
          write(out, `_expo/static/js/${p}.map`, MAP);
        }
        return { code: 0, stdout: '' };
      }
      return { code: 0, stdout: `Publishing...\n${JSON.stringify([{ id: 'u-ios', platform: 'ios', group: 'g', runtimeVersion: '1.2.0' }, { id: 'u-and', platform: 'android', group: 'g', runtimeVersion: '1.2.0' }])}` };
    };
    const log: string[] = [];
    const code = await main(['eas-update', '--platform', 'all', '--eas', 'eas', '--', '--branch', 'production', '--message', 'fix'], {
      cwd: root,
      env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'argus_up_test' },
      out: (l) => log.push(l),
      err: (l) => log.push(l),
      easExec: exec,
    });
    expect(code).toBe(0);
    expect(calls[0]!.argv.slice(0, 3)).toEqual(['npx', 'expo', 'export']);
    expect(calls[0]!.argv).toContain('--dump-sourcemap');
    const [iosId, androidId] = calls[0]!.ids;
    expect(iosId).toMatch(/^ios-ota-/);
    expect(androidId).toMatch(/^android-ota-/);
    expect(calls[1]!.argv).toEqual(['eas', 'update', '--skip-bundler', '--input-dir', join(root, 'dist'), '--json', '--non-interactive', '--platform', 'all', '--branch', 'production', '--message', 'fix']);
    expect(srv.sets.get(iosId!)!.manifest).toMatchObject({ platform: 'ios', update_id: 'u-ios' });
    expect(srv.sets.get(androidId!)!.manifest).toMatchObject({ platform: 'android', update_id: 'u-and' });
    expect(readRecord(root, 'ios')).toMatchObject({ source: 'eas-update', update_id: 'u-ios', status: 'uploaded' });
  });

  it('eas-update without credentials: publishes with one warning (auto), publishes nothing (required)', async () => {
    const root = tree({ 'package.json': '{}' });
    const calls: string[][] = [];
    const exec = async (argv: string[]): Promise<{ code: number; stdout: string }> => (calls.push(argv), { code: 0, stdout: '[]' });
    const log: string[] = [];
    expect(await easUpdate({ projectRoot: root, platforms: ['ios'], outDir: 'dist', easArgs: [], eas: ['eas'], parentSetIds: {}, exec }, { env: {}, log: (l) => log.push(l) })).toBe(0);
    expect(calls.map((c) => c[1])).toEqual(['expo', 'update']);
    expect(log.filter((l) => /NOT uploaded/.test(l))).toHaveLength(1);
    calls.length = 0;
    expect(await easUpdate({ projectRoot: root, platforms: ['ios'], outDir: 'dist', easArgs: [], eas: ['eas'], parentSetIds: {}, exec }, { env: { ARGUS_SYMBOL_UPLOAD: 'required' }, log: () => {} })).toBe(1);
    expect(calls).toEqual([]);
    expect(existsSync(join(root, 'dist'))).toBe(false);
  });

  it('reads the update list eas prints around other output', () => {
    expect(parseEasUpdateJson('noise\n[{"id":"a","platform":"ios"},{"x":1}]\n')).toEqual([{ id: 'a', platform: 'ios' }]);
    expect(parseEasUpdateJson('no json')).toEqual([]);
  });
});
