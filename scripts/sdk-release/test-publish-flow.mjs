#!/usr/bin/env node
// End-to-end test of the release flow against the local registry, with the real npm CLI:
//
//   node scripts/sdk-release/test-publish-flow.mjs [--work DIR] [--keep] [--no-native-core]
//
//  1. candidate <v>-rc.1: the registry refuses @getargus/node once and hides core for a few reads
//     → the run stops at node with an exact report (4 published, node failed, 1 not attempted)
//  2. the same publish again → resumes: 4 verified and skipped, 2 published
//  3. once more → nothing to do, all skipped
//  4. a different build of an already published version → stops, publishes nothing
//  5. a release candidate is refused for `latest`
//  6. clean projects against the registry copy of `next` (node project)
//  7. final <v> with --require-candidate: a tampered final is refused before anything is published;
//     the real final is published under `next`
//  8. promotion to latest: refused while a package lacks the version; a dist-tag failure stops it
//     part way with a report; the re-run completes; `npm install @getargus/node` gets <v>
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { ROOT, integrity, packages, parseArgs, run } from './lib.mjs';
import { startRegistry } from './registry.mjs';

const args = parseArgs(process.argv.slice(2), { keep: 'bool', 'no-native-core': 'bool', 'reuse-packs': 'bool' });
const work = path.resolve(args.work ?? fs.mkdtempSync(path.join(os.tmpdir(), 'argus-flow-')));
fs.mkdirSync(work, { recursive: true });
const base = packages()[0].version;
const rc = `${base}-rc.1`;
const S = path.join(ROOT, 'scripts/sdk-release');
const nc = args['no-native-core'] ? ['--no-native-core'] : [];

let reg;
const passed = [];
const ok = (what) => {
  passed.push(what);
  console.log(`ok   ${what}`);
};
const cleanup = async () => {
  await reg?.close();
  if (!args.keep) fs.rmSync(work, { recursive: true, force: true });
  else fs.rmSync(path.join(work, 'registry'), { recursive: true, force: true });
};

try {
  const packRc = path.join(work, 'packs-rc');
  const packFinal = path.join(work, 'packs-final');
  for (const [out, v] of [[packRc, rc], [packFinal, base]]) {
    if (args['reuse-packs'] && fs.existsSync(path.join(out, 'packs.json'))) continue;
    const r = await run('node', [path.join(S, 'pack.mjs'), '--out', out, '--version', v, ...nc]);
    assert.equal(r.code, 0, r.stderr);
  }
  // A test pack without the Rust core is refused by publish.mjs (on purpose); mark it as complete
  // for this test only, which is about the flow, not the content.
  if (args['no-native-core']) for (const d of [packRc, packFinal]) {
    const f = path.join(d, 'packs.json');
    fs.writeFileSync(f, JSON.stringify(JSON.parse(fs.readFileSync(f, 'utf8')).map((p) => ({ ...p, nativeCore: p.nativeCore === false ? undefined : p.nativeCore })), null, 2));
  }
  const order = JSON.parse(fs.readFileSync(path.join(packRc, 'packs.json'), 'utf8')).map((p) => p.name);

  fs.rmSync(path.join(work, 'registry'), { recursive: true, force: true });
  for (const f of fs.readdirSync(work)) if (/^(report|promote)-/.test(f)) fs.rmSync(path.join(work, f));
  reg = await startRegistry({ storage: path.join(work, 'registry') });
  const npmrc = path.join(work, 'npmrc');
  fs.writeFileSync(npmrc, `//127.0.0.1:${reg.port}/:_authToken=argus-test\n`);
  const env = { npm_config_userconfig: npmrc };
  const publish = async (dir, tag, extra = []) => {
    const report = path.join(work, `report-${Date.now()}.json`);
    const r = await run('node', [path.join(S, 'publish.mjs'), 'publish', '--dir', dir, '--registry', reg.url, '--tag', tag, '--poll-ms', '100', '--verify-timeout', '20', '--report', report, ...extra], { env });
    return { ...r, report: fs.existsSync(report) ? JSON.parse(fs.readFileSync(report, 'utf8')) : undefined };
  };
  const states = (r) => Object.fromEntries(r.report.rows.map((row) => [row.name, row.state]));
  // Asynchronous on purpose: the registry runs in this process and must keep answering.
  const view = async (spec, field) => (await run('npm', ['view', spec, field, '--registry', reg.url], { env })).stdout.trim();

  // 1
  const failAt = order.indexOf('@getargus/node');
  // npm itself retries a 5xx twice: the registry keeps refusing until the fault is lifted.
  reg.setFaults(`publish:@getargus/node:100,lag:@getargus/core@${rc}:3`);
  const r1 = await publish(packRc, 'next');
  assert.notEqual(r1.code, 0, 'the first run must fail');
  const s1 = states(r1);
  order.forEach((n, i) => assert.equal(s1[n], i < failAt ? 'published' : i === failAt ? 'failed' : 'not-attempted', `${n} after run 1: ${s1[n]}`));
  assert.match(r1.stdout, /To resume: .*run the same publish again/);
  assert.match(r1.report.rows[failAt].detail, /npm publish failed: .*503|injected fault/);
  ok(`1. failure at @getargus/node: ${failAt} published and verified (core read back through a stale registry), node reported failed with npm's error, ${order.length - failAt - 1} not attempted`);

  // 2
  reg.setFaults('publish:@getargus/node:0');
  const r2 = await publish(packRc, 'next');
  assert.equal(r2.code, 0, r2.stdout + r2.stderr);
  const s2 = states(r2);
  order.forEach((n, i) => assert.equal(s2[n], i < failAt ? 'skipped' : 'published', `${n} after run 2`));
  for (const n of order) assert.equal(await view(`${n}@next`, 'version'), rc);
  ok(`2. resume: ${failAt} verified and skipped, ${order.length - failAt} published; every package's next = ${rc}`);

  // 3
  const r3 = await publish(packRc, 'next');
  assert.equal(r3.code, 0);
  assert.ok(Object.values(states(r3)).every((s) => s === 'skipped'));
  ok('3. third run: nothing published, all six verified');

  // 4: same version, other content
  const tampered = path.join(work, 'packs-tampered');
  fs.cpSync(packRc, tampered, { recursive: true });
  const tamper = (dir, name) => {
    const list = JSON.parse(fs.readFileSync(path.join(dir, 'packs.json'), 'utf8'));
    const rec = list.find((p) => p.name === name);
    const x = path.join(work, `x-${Date.now()}`);
    fs.mkdirSync(x);
    execFileSync('tar', ['-xzf', path.join(dir, rec.file), '-C', x]);
    fs.appendFileSync(path.join(x, 'package/README.md'), '\nA different build.\n');
    execFileSync('tar', ['-czf', path.join(dir, rec.file), '-C', x, 'package']);
    rec.integrity = integrity(path.join(dir, rec.file));
    fs.writeFileSync(path.join(dir, 'packs.json'), JSON.stringify(list, null, 2));
    fs.rmSync(x, { recursive: true });
  };
  tamper(tampered, '@getargus/core');
  const r4 = await publish(tampered, 'next');
  assert.notEqual(r4.code, 0);
  assert.equal(states(r4)['@getargus/core'], 'failed');
  assert.match(r4.report.rows[0].detail, /already on the registry with other content/);
  assert.ok(r4.report.rows.slice(1).every((row) => row.state === 'not-attempted'));
  ok('4. a different build of a published version: stopped at core, nothing published');

  // 5
  const r5 = await publish(packRc, 'latest');
  assert.notEqual(r5.code, 0);
  assert.match(r5.stderr, /release candidate never goes to latest/);
  ok('5. a release candidate is refused for latest');

  // 6
  const r6 = await run('node', [path.join(S, 'clean-projects.mjs'), '--registry', reg.url, '--spec', 'next', '--only', 'node', '--work', path.join(work, 'clean')], { env });
  assert.equal(r6.code, 0, r6.stdout.slice(-3000) + r6.stderr);
  ok(`6. clean projects against the registry copy of next (${(r6.stdout.match(/^ok {3}/gm) ?? []).length} checks)`);

  // 7
  const tamperedFinal = path.join(work, 'packs-final-tampered');
  fs.cpSync(packFinal, tamperedFinal, { recursive: true });
  tamper(tamperedFinal, '@getargus/react-native');
  const r7a = await publish(tamperedFinal, 'next', ['--require-candidate']);
  assert.notEqual(r7a.code, 0);
  assert.match(r7a.stdout, /content differs from @getargus\/react-native@/);
  for (const n of order) assert.equal(await view(`${n}@${base}`, 'version'), '', `${n}@${base} must not exist`);
  ok('7a. a final that differs from the tested candidate is refused before anything is published');
  const r7 = await publish(packFinal, 'next', ['--require-candidate']);
  assert.equal(r7.code, 0, r7.stdout + r7.stderr);
  for (const row of r7.report.rows) assert.match(row.detail, new RegExp(`same content as ${rc.replace(/\./g, '\\.')}`));
  for (const n of order) assert.notEqual(await view(n, 'dist-tags.latest'), base, `${n}: latest must not move before promotion`);
  ok(`7. final ${base} published under next, each package proven equal to ${rc}`);

  // 8
  const promote = async (extra = []) => {
    const report = path.join(work, `promote-${Date.now()}.json`);
    const r = await run('node', [path.join(S, 'publish.mjs'), 'promote', '--version', base, '--registry', reg.url, '--dir', packFinal, '--report', report, ...extra], { env });
    return { ...r, report: fs.existsSync(report) ? JSON.parse(fs.readFileSync(report, 'utf8')) : undefined };
  };
  const r8a = await run('node', [path.join(S, 'publish.mjs'), 'promote', '--version', `${base}-rc.9`, '--tag', 'stable', '--registry', reg.url, '--dir', packFinal], { env });
  assert.notEqual(r8a.code, 0);
  assert.match(r8a.stdout, /NOT STARTED/);
  ok('8a. promotion of a version that is not on the registry changes nothing');
  const tagFail = order.indexOf('@getargus/expo');
  reg.setFaults('tag:@getargus/expo:100');
  const r8b = await promote();
  assert.notEqual(r8b.code, 0);
  const s8 = states(r8b);
  order.forEach((n, i) => assert.equal(s8[n], i < tagFail ? 'promoted' : i === tagFail ? 'failed' : 'not-attempted', `${n} promotion`));
  reg.setFaults('tag:@getargus/expo:0');
  const r8 = await promote();
  assert.equal(r8.code, 0, r8.stdout);
  const s8c = states(r8);
  order.forEach((n, i) => assert.equal(s8c[n], i < tagFail ? 'already-latest' : 'promoted'));
  const proj = path.join(work, 'latest');
  fs.mkdirSync(proj);
  fs.writeFileSync(path.join(proj, 'package.json'), '{"name":"p","version":"1.0.0","private":true}');
  fs.writeFileSync(path.join(proj, '.npmrc'), `@getargus:registry=${reg.url}\n`);
  const inst = await run('npm', ['install', '--no-audit', '--no-fund', '@getargus/node'], { cwd: proj, env });
  assert.equal(inst.code, 0, inst.stderr);
  assert.equal(JSON.parse(fs.readFileSync(path.join(proj, 'node_modules/@getargus/node/package.json'), 'utf8')).version, base);
  assert.equal(JSON.parse(fs.readFileSync(path.join(proj, 'node_modules/@getargus/core/package.json'), 'utf8')).version, base);
  ok(`8. promotion stopped at expo by a dist-tag failure (${tagFail} moved), the re-run finished it; npm install @getargus/node → ${base} with core ${base}`);

  await cleanup();
  console.log(`\npublish flow test passed (${passed.length} steps)`);
} catch (e) {
  console.error(`\npublish flow test FAILED: ${e.message}\n${e.stack}`);
  await cleanup();
  process.exit(1);
}
