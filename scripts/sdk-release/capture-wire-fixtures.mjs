#!/usr/bin/env node
// Records what a given SDK version really sends, for the protocol compatibility test
// (crates/e2e/tests/wire_compat.rs, fixtures/wire-compat/compat.json):
//
//   capture-wire-fixtures.mjs --sdk node --spec 0.3.0 [--registry URL] [--tarballs DIR]
//
// Installs @getargus/<sdk>@<spec> into a throwaway project with npm (from npmjs, another
// registry, or packed tarballs), runs the probe (one handled error, one warning message) against
// a local endpoint and writes the received batches to fixtures/wire-compat/<sdk>-<version>.json.
// Paths of this machine are replaced; ids and times are kept (the test renews them).
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { ROOT, must, parseArgs } from './lib.mjs';

const args = parseArgs(process.argv.slice(2));
const sdk = args.sdk;
if (!['node', 'react-native'].includes(sdk) || !args.spec) {
  console.error('usage: capture-wire-fixtures.mjs --sdk node|react-native --spec VERSION [--registry URL | --tarballs DIR]');
  process.exit(2);
}
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-wire-'));
try {
  fs.writeFileSync(path.join(dir, 'package.json'), '{"name":"wire","version":"1.0.0","private":true}');
  let deps = [`@getargus/${sdk}@${args.spec}`];
  if (args.tarballs) {
    const files = fs.readdirSync(args.tarballs).filter((f) => f.endsWith('.tgz'));
    const pick = (n) => path.join(args.tarballs, files.find((f) => f.startsWith(`getargus-${n}-`)));
    deps = [pick(sdk), pick('core')];
  }
  if (args.registry) fs.writeFileSync(path.join(dir, '.npmrc'), `@getargus:registry=${args.registry}\n`);
  // The React Native entry imports react (ArgusErrorBoundary); every React Native app has it.
  if (sdk === 'react-native') deps.push('react@19.2.3');
  await must('npm', ['install', '--no-audit', '--no-fund', ...deps], { cwd: dir, timeoutMs: 300_000 });
  fs.copyFileSync(path.join(ROOT, 'scripts/sdk-release/probe/capture.mjs'), path.join(dir, 'capture.mjs'));
  const probe = sdk === 'node' ? 'node-probe.mjs' : 'rn-probe.mjs';
  fs.copyFileSync(path.join(ROOT, 'scripts/sdk-release/probe', probe), path.join(dir, probe));
  const out = (await must('node', [probe, `@getargus/${sdk}`], { cwd: dir, timeoutMs: 60_000 })).stdout.trim().split('\n').pop();
  const got = JSON.parse(out.split(fs.realpathSync(dir)).join('/app').split(dir).join('/app').split(os.homedir()).join('/home'));
  const version = JSON.parse(fs.readFileSync(path.join(dir, 'node_modules/@getargus', sdk, 'package.json'), 'utf8')).version;
  const batches = got.batches.map((b) => b.batch);
  if (!batches.length) throw new Error('the SDK sent nothing');
  const file = path.join(ROOT, 'fixtures/wire-compat', `${sdk}-${version}.json`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify({ sdk: `@getargus/${sdk}`, version, captured: new Date().toISOString().slice(0, 10), batches }, null, 2)}\n`);
  console.log(`wrote ${path.relative(ROOT, file)}: ${batches.length} batch(es), ${batches.reduce((n, b) => n + b.events.length, 0)} events, sdk ${batches[0].sdk?.name} ${batches[0].sdk?.version}`);
} finally {
  fs.rmSync(dir, { recursive: true, force: true });
}
