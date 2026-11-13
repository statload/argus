#!/usr/bin/env node
// The packed-artefact suite (CI job `packages`, on every push):
//
//   node scripts/sdk-release/test-packages.mjs [--version V] [--no-native-core | --require-native-core]
//                                              [--packs DIR] [--only node,types,bundle,metro] [--work DIR] [--keep]
//
// 1. pack.mjs: build + `pnpm pack` every package, as the publish job does (default version: a
//    release candidate of the checkout's version, `<version>-rc.0`, so the stamping is exercised);
// 2. check-tarballs.mjs: the static checks;
// 3. a local registry (registry.mjs); publish.mjs puts the tarballs on it under `next`;
// 4. clean-projects.mjs installs `@getargus/*@next` from it into throwaway projects.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { ROOT, packages, parseArgs, run } from './lib.mjs';
import { startRegistry } from './registry.mjs';

const args = parseArgs(process.argv.slice(2), { 'no-native-core': 'bool', 'require-native-core': 'bool', keep: 'bool' });
const work = path.resolve(args.work ?? fs.mkdtempSync(path.join(os.tmpdir(), 'argus-packages-')));
fs.mkdirSync(work, { recursive: true });
const step = async (title, cmd, argv, env) => {
  console.log(`\n=== ${title}`);
  const r = await run(cmd, argv, { echo: true, env });
  if (r.code !== 0) {
    console.error(`\n${title}: FAILED (exit ${r.code})`);
    cleanup();
    process.exit(1);
  }
};
let registry;
const cleanup = () => {
  registry?.close();
  if (!args.keep) fs.rmSync(work, { recursive: true, force: true });
};

const packs = path.resolve(args.packs ?? path.join(work, 'packs'));
if (!args.packs) {
  const version = args.version ?? `${packages()[0].version}-rc.0`;
  await step(`pack ${version}`, 'node', [path.join(ROOT, 'scripts/sdk-release/pack.mjs'), '--out', packs, '--version', version, ...(args['no-native-core'] ? ['--no-native-core'] : [])]);
}
await step('static checks of the tarballs', 'node', [path.join(ROOT, 'scripts/sdk-release/check-tarballs.mjs'), packs, ...(args['require-native-core'] ? ['--require-native-core'] : []), '--sizes', path.join(work, 'sizes.json')]);

registry = await startRegistry({ storage: path.join(work, 'registry') });
const npmrc = path.join(work, 'npmrc');
fs.writeFileSync(npmrc, `//127.0.0.1:${registry.port}/:_authToken=argus-test\n`);
const env = { npm_config_userconfig: npmrc };
// A test tarball without the Rust core is refused by publish.mjs; the local registry gets it raw.
const list = JSON.parse(fs.readFileSync(path.join(packs, 'packs.json'), 'utf8'));
if (list.some((p) => p.nativeCore === false)) {
  for (const p of list) await step(`npm publish ${p.file} (test tarball) to the local registry`, 'npm', ['publish', path.join(packs, p.file), '--tag', 'next', '--registry', registry.url], env);
} else {
  await step('publish.mjs to the local registry (tag next)', 'node', [path.join(ROOT, 'scripts/sdk-release/publish.mjs'), 'publish', '--dir', packs, '--registry', registry.url, '--tag', 'next', '--poll-ms', '200'], env);
}
await step('clean projects from the local registry', 'node', [path.join(ROOT, 'scripts/sdk-release/clean-projects.mjs'), '--registry', registry.url, '--spec', 'next', '--work', path.join(work, 'projects'), ...(args.only ? ['--only', args.only] : []), '--sizes', path.join(work, 'bundle-sizes.json'), '--keep'], env);
cleanup();
console.log('\npacked-artefact suite passed');
