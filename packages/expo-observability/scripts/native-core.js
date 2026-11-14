#!/usr/bin/env node
// Bookkeeping for the prebuilt Rust mobile core that ships inside this package
// (native-core/, built by scripts/mobile-core-build.sh — see docs/adr/0009-mobile-rust-core.md).
//
//   write-manifest   after a build: record every artefact (size, sha256), the hash of the sources
//                    it was built from and the toolchain → native-core/manifest.json
//   check            before packing (`prepack`): the artefacts for both platforms are present, are
//                    the files the manifest describes, and were built from the sources in this
//                    checkout. A tarball must never carry binaries of some other source state.
//   report           size table per ABI; `--budget` fails when an artefact is over its budget
//   source-hash      print the source hash
//
// The binaries are not committed: they are build output. CI builds them on every change
// (.github/workflows/ci.yml, job `mobile-core`) and the publish workflow builds them from the
// tagged commit before packing.
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const PACKAGE = path.resolve(__dirname, '..');
const REPO = path.resolve(PACKAGE, '../..');
const OUT = path.join(PACKAGE, 'native-core');
const MANIFEST = path.join(OUT, 'manifest.json');
const CRATE = path.join(REPO, 'crates/mobile-core');
// The workspace crate the core links (MIT, ADR 0031): its sources decide the binaries as much as the core's.
const SHAPES = path.join(REPO, 'crates/scrub-shapes');

// Size budget per shipped binary, in bytes (ADR 0009, "Binary size"). Raising one is a decision,
// not a side effect: change the ADR with it.
const BUDGET = {
  'android/jniLibs/arm64-v8a/libargus_core.so': 640 * 1024,
  'android/jniLibs/armeabi-v7a/libargus_core.so': 512 * 1024,
  'android/jniLibs/x86_64/libargus_core.so': 704 * 1024,
};
const REQUIRED = [
  'android/jniLibs/arm64-v8a/libargus_core.so',
  'android/jniLibs/armeabi-v7a/libargus_core.so',
  'android/jniLibs/x86_64/libargus_core.so',
  'ios/ArgusCore.xcframework/Info.plist',
  'ios/ArgusCore.xcframework/ios-arm64/libargus_core.a',
  'ios/ArgusCore.xcframework/ios-arm64/Headers/ArgusCoreFFI/argus_core.h',
  'ios/ArgusCore.xcframework/ios-arm64/Headers/ArgusCoreFFI/module.modulemap',
  'ios/ArgusCore.xcframework/ios-arm64_x86_64-simulator/libargus_core.a',
];

function walk(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, out);
    else if (entry.name !== '.DS_Store') out.push(full);
  }
  return out;
}

const sha256 = (data) => crypto.createHash('sha256').update(data).digest('hex');

/** The lock entries of the crates linked into the core (name, version, checksum). */
function lockedDependencies() {
  const lock = fs.readFileSync(path.join(REPO, 'Cargo.lock'), 'utf8');
  const names = ['regex-lite', 'unicode-properties', 'jni-sys', 'argus-scrub-shapes', 'argus-mobile-core'];
  return lock
    .split('\n[[package]]\n')
    .filter((block) => names.some((n) => block.startsWith(`name = "${n}"\n`)))
    .join('\n');
}

/** `[profile.mobile]` of the workspace manifest: it decides what the binary is. */
function mobileProfile() {
  const manifest = fs.readFileSync(path.join(REPO, 'Cargo.toml'), 'utf8');
  const at = manifest.indexOf('[profile.mobile]');
  if (at === -1) throw new Error('Cargo.toml has no [profile.mobile]');
  const rest = manifest.slice(at);
  const next = rest.indexOf('\n[', 1);
  return next === -1 ? rest : rest.slice(0, next);
}

/** Everything that determines the binaries: crate sources, header, pinned dependencies, profile, toolchain, build script. */
function sourceHash() {
  if (!fs.existsSync(CRATE)) return undefined; // an unpacked npm tarball has no crate next to it
  const h = crypto.createHash('sha256');
  const files = [path.join(CRATE, 'Cargo.toml'), ...walk(path.join(CRATE, 'src')), ...walk(path.join(CRATE, 'include')), path.join(SHAPES, 'Cargo.toml'), ...walk(path.join(SHAPES, 'src')), path.join(REPO, 'rust-toolchain.toml'), path.join(REPO, 'scripts/mobile-core-build.sh')];
  for (const file of files) {
    h.update(path.relative(REPO, file).split(path.sep).join('/'));
    h.update('\0');
    h.update(fs.readFileSync(file));
    h.update('\0');
  }
  h.update(lockedDependencies());
  h.update('\0');
  h.update(mobileProfile());
  return h.digest('hex');
}

function abiVersion() {
  const m = /pub const ABI_VERSION: u32 = (\d+);/.exec(fs.readFileSync(path.join(CRATE, 'src/lib.rs'), 'utf8'));
  if (!m) throw new Error('ABI_VERSION not found in crates/mobile-core/src/lib.rs');
  return Number(m[1]);
}

function artefacts() {
  if (!fs.existsSync(OUT)) return [];
  return walk(OUT)
    .filter((f) => f !== MANIFEST)
    .map((f) => {
      const data = fs.readFileSync(f);
      return { path: path.relative(OUT, f).split(path.sep).join('/'), bytes: data.length, sha256: sha256(data) };
    });
}

function writeManifest() {
  const files = artefacts();
  if (files.length === 0) throw new Error(`nothing built under ${path.relative(REPO, OUT)}`);
  let rustc = 'unknown';
  try {
    rustc = execFileSync('rustc', ['-V'], { cwd: REPO, encoding: 'utf8' }).trim();
  } catch {
    /* the manifest still describes the files */
  }
  const manifest = {
    abi_version: abiVersion(),
    package_version: JSON.parse(fs.readFileSync(path.join(PACKAGE, 'package.json'), 'utf8')).version,
    source_sha256: sourceHash(),
    rustc,
    ios_deployment_target: process.env.IPHONEOS_DEPLOYMENT_TARGET || '16.4',
    android_min_api: Number(process.env.ARGUS_ANDROID_MIN_API || 24),
    android_ndk: process.env.ARGUS_ANDROID_NDK_VERSION || '27.1.12297006',
    files,
  };
  fs.writeFileSync(MANIFEST, `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`wrote ${path.relative(REPO, MANIFEST)} (${files.length} files)`);
}

function readManifest() {
  if (!fs.existsSync(MANIFEST)) {
    throw new Error(
      'native-core/manifest.json is missing: the Rust mobile core has not been built.\n' +
        '  Build it with scripts/mobile-core-build.sh (needs rustup, Xcode and an Android NDK), or download the\n' +
        '  `mobile-core` artefact of the CI run for this commit into packages/expo-observability/native-core/.',
    );
  }
  return JSON.parse(fs.readFileSync(MANIFEST, 'utf8'));
}

function check() {
  const manifest = readManifest();
  const problems = [];
  const listed = new Map(manifest.files.map((f) => [f.path, f]));
  for (const required of REQUIRED) if (!listed.has(required)) problems.push(`missing from the manifest: ${required}`);
  const present = new Map(artefacts().map((f) => [f.path, f]));
  for (const [name, entry] of listed) {
    const actual = present.get(name);
    if (!actual) problems.push(`missing file: ${name}`);
    else if (actual.sha256 !== entry.sha256) problems.push(`differs from the manifest: ${name}`);
  }
  for (const name of present.keys()) if (!listed.has(name)) problems.push(`not in the manifest: ${name}`);
  const current = sourceHash();
  if (current !== undefined && manifest.source_sha256 !== current) {
    problems.push('the binaries were built from other sources than this checkout (crates/mobile-core or crates/scrub-shapes changed since): rebuild with scripts/mobile-core-build.sh');
  }
  if (current !== undefined && manifest.abi_version !== abiVersion()) problems.push(`ABI version ${manifest.abi_version} != ${abiVersion()}`);
  if (problems.length > 0) throw new Error(`native-core is not publishable:\n  - ${problems.join('\n  - ')}`);
  console.log(`native-core ok: ${manifest.files.length} files, ABI ${manifest.abi_version}, source ${manifest.source_sha256.slice(0, 12)}`);
}

function report(enforce) {
  const manifest = readManifest();
  const kib = (n) => `${(n / 1024).toFixed(1)} KiB`;
  const rows = manifest.files
    .filter((f) => f.path.endsWith('.so') || f.path.endsWith('.a'))
    .map((f) => ({ ...f, budget: BUDGET[f.path] }));
  const lines = ['| Artefact | Size | Budget |', '|---|---:|---:|'];
  let over = 0;
  for (const r of rows) {
    const bad = r.budget !== undefined && r.bytes > r.budget;
    over += bad ? 1 : 0;
    lines.push(`| \`${r.path}\` | ${kib(r.bytes)} | ${r.budget === undefined ? '— (static archive; see ADR 0009)' : kib(r.budget)}${bad ? ' **OVER**' : ''} |`);
  }
  const total = manifest.files.reduce((n, f) => n + f.bytes, 0);
  lines.push(`| all ${manifest.files.length} files | ${kib(total)} | |`);
  const text = `### Rust mobile core artefacts (ABI ${manifest.abi_version}, ${manifest.rustc})\n\n${lines.join('\n')}\n`;
  console.log(text);
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${text}\n`);
  if (enforce && over > 0) throw new Error(`${over} artefact(s) over the size budget of ADR 0009`);
}

try {
  const [command, flag] = process.argv.slice(2);
  if (command === 'write-manifest') writeManifest();
  else if (command === 'check') check();
  else if (command === 'report') report(flag === '--budget');
  else if (command === 'source-hash') console.log(sourceHash());
  else {
    console.error('usage: native-core.js write-manifest | check | report [--budget] | source-hash');
    process.exit(2);
  }
} catch (e) {
  console.error(`@getargus/expo: ${e.message}`);
  process.exit(1);
}
