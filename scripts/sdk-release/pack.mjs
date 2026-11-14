#!/usr/bin/env node
// Packs every SDK package exactly the way the publish job does: build, then `pnpm pack` in each
// package directory (pnpm turns `workspace:*` into the exact version; @getargus/expo's `prepack`
// refuses to pack without a complete Rust core built from this checkout).
//
//   node scripts/sdk-release/pack.mjs --out DIR [--version V] [--no-native-core] [--no-build]
//
//   --version V        stamp V (e.g. 0.7.0-rc.1) into every package and version constant for the
//                      build, put the files back afterwards (a release candidate of this commit)
//   --no-native-core   pack @getargus/expo without native-core/ (a checkout without the Rust build);
//                      such a tarball is for tests only and is marked so in packs.json
//
// Writes DIR/*.tgz and DIR/packs.json (name, version, file, integrity, sizes), in publish order.
import fs from 'node:fs';
import path from 'node:path';
import { ROOT, integrity, must, packages, parseArgs, publishOrder, readTarball, stamp } from './lib.mjs';

const args = parseArgs(process.argv.slice(2), { 'no-native-core': 'bool', 'no-build': 'bool' });
if (!args.out) {
  console.error('usage: pack.mjs --out DIR [--version V] [--no-native-core] [--no-build]');
  process.exit(2);
}
const out = path.resolve(args.out);
fs.mkdirSync(out, { recursive: true });
for (const f of fs.readdirSync(out)) if (f.endsWith('.tgz') || f === 'packs.json') fs.rmSync(path.join(out, f));

const restore = args.version ? stamp(args.version) : () => {};
const nativeCore = path.join(ROOT, 'packages/expo-observability/native-core');
const parked = `${nativeCore}.parked-by-pack`;
let movedCore = false;
// An interrupted run must not leave stamped versions or a parked core behind.
for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    if (movedCore) fs.renameSync(parked, nativeCore);
    restore();
    process.exit(130);
  });
}
try {
  if (!args['no-build']) await must('pnpm', ['--filter', './packages/*', 'build'], { echo: false });
  if (args['no-native-core'] && fs.existsSync(nativeCore)) {
    fs.renameSync(nativeCore, parked);
    movedCore = true;
  }
  const list = publishOrder(packages());
  const records = [];
  for (const p of list) {
    const before = new Set(fs.readdirSync(out));
    const ignore = p.name === '@getargus/expo' && args['no-native-core'] ? ['--ignore-scripts'] : [];
    await must('pnpm', ['pack', ...ignore, '--pack-destination', out], { cwd: p.dir });
    const made = fs.readdirSync(out).filter((f) => f.endsWith('.tgz') && !before.has(f));
    if (made.length !== 1) throw new Error(`${p.name}: expected one new tarball, got ${made.join(', ') || 'none'}`);
    const file = path.join(out, made[0]);
    const entries = readTarball(file);
    const manifest = JSON.parse(entries.find((e) => e.path === 'package.json').data.toString('utf8'));
    records.push({
      name: manifest.name,
      version: manifest.version,
      file: made[0],
      integrity: integrity(file),
      size: fs.statSync(file).size,
      unpackedSize: entries.reduce((n, e) => n + e.size, 0),
      fileCount: entries.length,
      nativeCore: p.name === '@getargus/expo' ? entries.some((e) => e.path === 'native-core/manifest.json') : undefined,
    });
    console.log(`packed ${manifest.name}@${manifest.version} (${made[0]}, ${entries.length} files)`);
  }
  fs.writeFileSync(path.join(out, 'packs.json'), `${JSON.stringify(records, null, 2)}\n`);
} finally {
  if (movedCore) fs.renameSync(parked, nativeCore);
  restore();
}
// dist/ now carries the stamped version; build again so the checkout's own build is its own version.
if (args.version && !args['no-build']) await must('pnpm', ['--filter', './packages/*', 'build']);
