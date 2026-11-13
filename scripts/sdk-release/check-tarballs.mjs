#!/usr/bin/env node
// Static checks of the packed SDK tarballs, as npm would receive them (no install):
//
//   node scripts/sdk-release/check-tarballs.mjs DIR [--require-native-core] [--sizes FILE]
//
// * manifests: no `workspace:` range left, our own packages pinned to the exact version, all six
//   on one version, the version constants in the built code equal to it, license MIT;
// * contents: LICENSE + README; no source maps, tests, build configs, secrets or paths of the
//   build machine; every file `main` / `module` / `types` / `react-native` / `bin` / `exports`
//   names is in the tarball, every `exports` condition lists `types` first and the ESM / CJS
//   targets have the matching declaration flavour;
// * @getargus/expo: with --require-native-core, every iOS slice (device arm64; simulator arm64 +
//   x86_64) and Android ABI (arm64-v8a, armeabi-v7a, x86_64) is there, has the architecture its
//   path says (Mach-O / ELF headers read), matches native-core/manifest.json byte for byte, and
//   the 64-bit .so files have 16 KiB aligned LOAD segments. Without the flag, a tarball must
//   contain either the complete core or none of it;
// * sizes against scripts/sdk-release/budgets.json (tarball and unpacked), written as a Markdown
//   table (stdout, $GITHUB_STEP_SUMMARY) and as JSON (--sizes FILE).
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, SCOPE, kib, parseArgs, readTarball } from './lib.mjs';

const args = parseArgs(process.argv.slice(2), { 'require-native-core': 'bool' });
const dir = args._[0] && path.resolve(args._[0]);
if (!dir || !fs.existsSync(path.join(dir, 'packs.json'))) {
  console.error('usage: check-tarballs.mjs DIR [--require-native-core] [--sizes FILE]   (DIR made by pack.mjs)');
  process.exit(2);
}
const packs = JSON.parse(fs.readFileSync(path.join(dir, 'packs.json'), 'utf8'));
const budgets = JSON.parse(fs.readFileSync(path.join(ROOT, 'scripts/sdk-release/budgets.json'), 'utf8'));

const problems = [];
const fail = (pkg, msg) => problems.push(`${pkg}: ${msg}`);

const versions = new Set(packs.map((p) => p.version));
if (versions.size !== 1) problems.push(`packages are on different versions: ${packs.map((p) => `${p.name}@${p.version}`).join(', ')}`);
const names = new Set(packs.map((p) => p.name));

const FORBIDDEN = [
  [/\.map$/, 'source map'],
  [/(^|\/)(test|tests|Tests|__tests__|__mocks__|typetest)\//, 'test file'],
  [/\.(test|spec)\.[cm]?[jt]sx?$/, 'test file'],
  [/(^|\/)(tsconfig[^/]*\.json|tsup\.config\.[cm]?[jt]s|vitest\.config\.[cm]?[jt]s|\.eslintrc[^/]*)$/, 'build configuration'],
  [/(^|\/)\.(env|npmrc|DS_Store|git)([./]|$)/, 'local file'],
  [/\.(pem|key|p12|keystore|jks|mobileprovision)$/, 'key material'],
  [/(^|\/)\.parked-by-pack/, 'leftover of an interrupted pack'],
];
const SECRET_CONTENT = [
  [/-----BEGIN [A-Z ]*PRIVATE KEY-----/, 'private key'],
  [/\bnpm_[A-Za-z0-9]{36}\b/, 'npm token'],
  [/\bgh[pousr]_[A-Za-z0-9]{36,}\b/, 'GitHub token'],
  [/\bAKIA[0-9A-Z]{16}\b/, 'AWS access key id'],
  [/\bsk-ant-[A-Za-z0-9_-]{20,}/, 'Anthropic API key'],
  [/\/Users\/[a-z][\w.-]*\/|\/home\/runner\/|\/private\/var\/folders\//, 'path of the build machine'],
];
const TEXT = /\.(json|[cm]?js|[cm]?ts|d\.[cm]?ts|swift|kt|gradle|podspec|md|h|modulemap|plist|xcprivacy|xml)$|LICENSE$/;

function exportTargets(exp, trail = []) {
  // [{ conditions: [...], target }]
  if (typeof exp === 'string') return [{ conditions: trail, target: exp }];
  if (exp === null || typeof exp !== 'object') return [];
  return Object.entries(exp).flatMap(([k, v]) => exportTargets(v, [...trail, k]));
}

function checkConditionOrder(pkg, exp, where) {
  if (!exp || typeof exp !== 'object') return;
  const keys = Object.keys(exp);
  if (keys.some((k) => k.startsWith('.'))) {
    for (const [k, v] of Object.entries(exp)) checkConditionOrder(pkg, v, `${where}${k}`);
    return;
  }
  if (keys.includes('types') && keys[0] !== 'types') fail(pkg, `exports ${where}: "types" must be the first condition (TypeScript stops at the first match), got ${keys.join(', ')}`);
  if (keys.includes('default') && keys[keys.length - 1] !== 'default') fail(pkg, `exports ${where}: "default" must be the last condition`);
  for (const [k, v] of Object.entries(exp)) checkConditionOrder(pkg, v, `${where} ${k}`);
}

// ---- Mach-O / ELF, enough to name the architecture of a slice
const CPU = { 0x0100000c: 'arm64', 0x01000007: 'x86_64', 12: 'armv7', 7: 'i386' };
function machoArchs(buf) {
  const magic = buf.readUInt32BE(0);
  if (magic === 0xcafebabe || magic === 0xcafebabf) {
    const n = buf.readUInt32BE(4);
    const out = [];
    const step = magic === 0xcafebabf ? 32 : 20;
    for (let i = 0; i < n; i++) out.push(CPU[buf.readUInt32BE(8 + i * step)] ?? `cpu ${buf.readUInt32BE(8 + i * step)}`);
    return out;
  }
  if (buf.subarray(0, 8).toString('latin1') === '!<arch>\n') {
    // A thin static archive: the architecture of its first Mach-O member.
    let off = 8;
    while (off + 60 <= buf.length) {
      const size = parseInt(buf.subarray(off + 48, off + 58).toString('latin1').trim(), 10);
      let name = buf.subarray(off, off + 16).toString('latin1').trim();
      let body = off + 60;
      let len = size;
      const bsd = /^#1\/(\d+)$/.exec(name);
      if (bsd) {
        const n = Number(bsd[1]);
        name = buf.subarray(body, body + n).toString('latin1').replace(/\0+$/, '');
        body += n;
        len -= n;
      }
      if (len >= 8 && buf.readUInt32LE(body) === 0xfeedfacf) return [CPU[buf.readUInt32LE(body + 4)] ?? `cpu ${buf.readUInt32LE(body + 4)}`];
      off += 60 + size + (size % 2);
    }
    return [];
  }
  if (buf.readUInt32LE(0) === 0xfeedfacf) return [CPU[buf.readUInt32LE(4)]];
  return [];
}
const ELF_MACHINE = { 183: 'arm64-v8a', 40: 'armeabi-v7a', 62: 'x86_64', 3: 'x86' };
function elfInfo(buf) {
  if (buf.readUInt32BE(0) !== 0x7f454c46) return undefined;
  const is64 = buf[4] === 2;
  const machine = buf.readUInt16LE(18);
  const loads = [];
  const phoff = is64 ? Number(buf.readBigUInt64LE(32)) : buf.readUInt32LE(28);
  const phentsize = buf.readUInt16LE(is64 ? 54 : 42);
  const phnum = buf.readUInt16LE(is64 ? 56 : 44);
  for (let i = 0; i < phnum; i++) {
    const o = phoff + i * phentsize;
    if (buf.readUInt32LE(o) !== 1) continue; // PT_LOAD
    loads.push(is64 ? Number(buf.readBigUInt64LE(o + 48)) : buf.readUInt32LE(o + 28));
  }
  return { abi: ELF_MACHINE[machine] ?? `machine ${machine}`, is64, loads };
}

const EXPECT_IOS = { 'ios-arm64': ['arm64'], 'ios-arm64_x86_64-simulator': ['arm64', 'x86_64'] };
const EXPECT_ANDROID = ['arm64-v8a', 'armeabi-v7a', 'x86_64'];

function checkNativeCore(pkg, entries, required) {
  const core = entries.filter((e) => e.path.startsWith('native-core/'));
  if (core.length === 0) {
    if (required) fail(pkg, 'native-core/ is missing: the Rust mobile core is not in the tarball');
    return { present: false };
  }
  const byPath = new Map(core.map((e) => [e.path.slice('native-core/'.length), e]));
  const manifestEntry = byPath.get('manifest.json');
  if (!manifestEntry) {
    fail(pkg, 'native-core/ without manifest.json');
    return { present: true };
  }
  const manifest = JSON.parse(manifestEntry.data.toString('utf8'));
  for (const f of manifest.files) {
    const e = byPath.get(f.path);
    if (!e) fail(pkg, `native-core/${f.path} is in the manifest but not in the tarball`);
    else if (crypto.createHash('sha256').update(e.data).digest('hex') !== f.sha256) fail(pkg, `native-core/${f.path} differs from its manifest entry`);
  }
  for (const p of byPath.keys()) if (p !== 'manifest.json' && !manifest.files.some((f) => f.path === p)) fail(pkg, `native-core/${p} is not in the manifest`);
  const found = { ios: {}, android: {} };
  for (const [slice, archs] of Object.entries(EXPECT_IOS)) {
    const lib = byPath.get(`ios/ArgusCore.xcframework/${slice}/libargus_core.a`);
    if (!lib) {
      fail(pkg, `iOS slice ${slice} is missing`);
      continue;
    }
    const got = machoArchs(lib.data).sort();
    found.ios[slice] = got;
    if (got.join(',') !== [...archs].sort().join(',')) fail(pkg, `iOS slice ${slice} has architectures [${got}], expected [${archs}]`);
    for (const h of ['Headers/ArgusCoreFFI/argus_core.h', 'Headers/ArgusCoreFFI/module.modulemap'])
      if (!byPath.has(`ios/ArgusCore.xcframework/${slice}/${h}`)) fail(pkg, `iOS slice ${slice}: ${h} is missing`);
  }
  const plist = byPath.get('ios/ArgusCore.xcframework/Info.plist');
  if (!plist) fail(pkg, 'ArgusCore.xcframework/Info.plist is missing');
  else for (const slice of Object.keys(EXPECT_IOS)) if (!plist.data.toString('utf8').includes(`<string>${slice}</string>`)) fail(pkg, `Info.plist does not list ${slice}`);
  for (const abi of EXPECT_ANDROID) {
    const so = byPath.get(`android/jniLibs/${abi}/libargus_core.so`);
    if (!so) {
      fail(pkg, `Android ABI ${abi} is missing`);
      continue;
    }
    const info = elfInfo(so.data);
    found.android[abi] = info?.abi;
    if (!info) fail(pkg, `${abi}/libargus_core.so is not an ELF file`);
    else {
      if (info.abi !== abi) fail(pkg, `${abi}/libargus_core.so is built for ${info.abi}`);
      if (info.is64 && info.loads.some((a) => a !== 0x4000)) fail(pkg, `${abi}/libargus_core.so: LOAD segments not 16 KiB aligned (${info.loads.map((a) => `0x${a.toString(16)}`)})`);
    }
  }
  const extraAbis = [...byPath.keys()].filter((p) => p.startsWith('android/jniLibs/')).map((p) => p.split('/')[2]).filter((a) => !EXPECT_ANDROID.includes(a));
  if (extraAbis.length) fail(pkg, `unexpected Android ABIs: ${[...new Set(extraAbis)]}`);
  return { present: true, abi: manifest.abi_version, found, bytes: core.reduce((n, e) => n + e.size, 0) };
}

const sizes = [];
for (const rec of packs) {
  const pkg = `${rec.name}@${rec.version}`;
  const entries = readTarball(path.join(dir, rec.file));
  const files = new Map(entries.map((e) => [e.path, e]));
  const manifest = JSON.parse(files.get('package.json').data.toString('utf8'));

  // ---- manifest
  for (const kind of ['dependencies', 'devDependencies', 'peerDependencies', 'optionalDependencies']) {
    for (const [dep, range] of Object.entries(manifest[kind] ?? {})) {
      if (String(range).startsWith('workspace:')) fail(pkg, `${kind}.${dep} is still "${range}"`);
      if (dep.startsWith(SCOPE) && names.has(dep) && kind !== 'devDependencies' && kind !== 'peerDependencies' && range !== rec.version)
        fail(pkg, `${kind}.${dep} is "${range}", expected exactly ${rec.version} (packages move in lockstep)`);
      if (dep.startsWith(SCOPE) && kind === 'peerDependencies' && range !== rec.version && range !== `>=${rec.version}` && !String(range).includes(rec.version))
        fail(pkg, `peerDependencies.${dep} is "${range}", which does not include ${rec.version}`);
    }
  }
  if (manifest.license !== 'MIT') fail(pkg, `license is ${manifest.license}, expected MIT`);
  if (manifest.private) fail(pkg, 'package is private');
  if (manifest.publishConfig?.access !== 'public') fail(pkg, 'publishConfig.access is not "public" (a scoped package is private by default)');
  if (!manifest.repository?.url) fail(pkg, 'repository.url is missing (npm provenance needs it)');

  // ---- licence and readme
  const license = files.get('LICENSE');
  if (!license) fail(pkg, 'LICENSE is missing');
  else if (!/^MIT License/m.test(license.data.toString('utf8'))) fail(pkg, 'LICENSE is not the MIT licence text');
  if (!files.has('README.md')) fail(pkg, 'README.md is missing');

  // ---- forbidden files and content
  for (const e of entries) {
    for (const [re, what] of FORBIDDEN) if (re.test(e.path)) fail(pkg, `${what} shipped: ${e.path}`);
    if (TEXT.test(e.path)) {
      const text = e.data.toString('utf8');
      for (const [re, what] of SECRET_CONTENT) if (re.test(text)) fail(pkg, `${what} in ${e.path}: ${text.match(re)[0].slice(0, 40)}`);
    }
  }

  // ---- entry points
  const referenced = [];
  for (const field of ['main', 'module', 'types', 'typings', 'react-native', 'browser']) if (typeof manifest[field] === 'string') referenced.push([field, manifest[field]]);
  for (const [bin, target] of Object.entries(typeof manifest.bin === 'string' ? { [manifest.name]: manifest.bin } : manifest.bin ?? {})) referenced.push([`bin.${bin}`, target]);
  for (const t of exportTargets(manifest.exports ?? {})) referenced.push([`exports ${t.conditions.join(' ')}`, t.target]);
  for (const [field, target] of referenced) {
    const rel = target.replace(/^\.\//, '');
    if (!files.has(rel)) fail(pkg, `${field} -> ${target}, which is not in the tarball`);
  }
  checkConditionOrder(pkg, manifest.exports, '');
  const esm = manifest.type === 'module';
  for (const t of exportTargets(manifest.exports ?? {})) {
    const c = t.conditions;
    if (t.target.endsWith('package.json')) continue;
    const isTypes = c.includes('types');
    if (c.includes('import') && isTypes && !/\.d\.(m?ts|ts)$/.test(t.target)) fail(pkg, `exports ${c.join(' ')} -> ${t.target}: ESM types should be .d.ts / .d.mts`);
    if (c.includes('require') && isTypes && !/\.d\.cts$/.test(t.target) && esm) fail(pkg, `exports ${c.join(' ')} -> ${t.target}: CJS types of a "type": "module" package must be .d.cts`);
    if (c.includes('require') && !isTypes && esm && !t.target.endsWith('.cjs')) fail(pkg, `exports ${c.join(' ')} -> ${t.target}: require target of a "type": "module" package must be .cjs`);
    if (c.includes('import') && !isTypes && !esm && !t.target.endsWith('.mjs')) fail(pkg, `exports ${c.join(' ')} -> ${t.target}: import target of a CommonJS package must be .mjs`);
  }
  if (manifest.bin) for (const target of Object.values(typeof manifest.bin === 'string' ? { x: manifest.bin } : manifest.bin)) {
    const e = files.get(target.replace(/^\.\//, ''));
    if (e && !e.data.toString('utf8').startsWith('#!')) fail(pkg, `bin ${target} has no #! line`);
  }

  // ---- version constants in the shipped code
  for (const e of entries) {
    if (!/\.(c?js|ts|swift|kt|gradle)$/.test(e.path) || /\.d\.c?ts$/.test(e.path)) continue;
    const text = e.data.toString('utf8');
    const res = [/\b(?:CORE_)?SDK_VERSION\s*=\s*["']([^"']+)["']/g, /\bsdkVersion\s*=\s*"([^"]+)"/g, /\bsdk:\s*\{\s*name:\s*["'][^"']+["'],\s*version:\s*["']([^"']+)["']/g, /^version\s*=\s*'([^']+)'/gm, /versionName\s+'([^']+)'/g];
    for (const re of res) for (const m of text.matchAll(re)) if (m[1] !== rec.version) fail(pkg, `${e.path} carries version ${m[1]}`);
  }

  // ---- @getargus/expo: the Rust core
  let core;
  if (rec.name === '@getargus/expo') core = checkNativeCore(pkg, entries, args['require-native-core']);

  // ---- size
  const budget = budgets.packages[rec.name];
  const coreBytes = core?.bytes ?? 0;
  const row = { name: rec.name, version: rec.version, files: entries.length, tarball: rec.size, unpacked: rec.unpackedSize, unpackedWithoutCore: rec.unpackedSize - coreBytes, nativeCore: core?.present };
  sizes.push(row);
  if (!budget) fail(pkg, 'no size budget in scripts/sdk-release/budgets.json');
  else {
    if (row.unpackedWithoutCore > budget.unpacked) fail(pkg, `unpacked ${kib(row.unpackedWithoutCore)} is over its budget of ${kib(budget.unpacked)}`);
    if (!core?.present && row.tarball > budget.tarball) fail(pkg, `tarball ${kib(row.tarball)} is over its budget of ${kib(budget.tarball)}`);
  }
}

const table = [
  '| Package | Files | Tarball | Unpacked | Budget (unpacked, without the Rust core) |',
  '|---|---:|---:|---:|---:|',
  ...sizes.map((s) => `| \`${s.name}\` | ${s.files} | ${kib(s.tarball)} | ${kib(s.unpacked)}${s.nativeCore ? ` (${kib(s.unpackedWithoutCore)} without the core)` : ''} | ${budgets.packages[s.name] ? kib(budgets.packages[s.name].unpacked) : '—'} |`),
].join('\n');
console.log(`### SDK tarballs (${[...versions].join(', ')})\n\n${table}\n`);
if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### SDK tarballs\n\n${table}\n\n`);
if (args.sizes) fs.writeFileSync(args.sizes, `${JSON.stringify(sizes, null, 2)}\n`);

if (problems.length) {
  console.error(`${problems.length} problem(s) in the packed SDKs:\n  - ${problems.join('\n  - ')}`);
  process.exit(1);
}
console.log(`tarballs ok: ${packs.length} packages, version ${[...versions][0]}`);
