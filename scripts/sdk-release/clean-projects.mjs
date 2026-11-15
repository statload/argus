#!/usr/bin/env node
// Installs the SDKs from a registry (never from workspace links) into throwaway projects with npm and
// proves what a user gets:
//
//   clean-projects.mjs --registry URL --spec V|TAG [--work DIR] [--only node,types,bundle,metro] [--keep]
//
//   node    every export of every package loads with ESM import and with CJS require and both
//           give the same names; the `argus-build` bin runs; one copy of @getargus/core; the Node
//           SDK delivers the same batches (shape and values) as the monorepo build, ESM and CJS
//   types   tsc (the repository's version, strict, skipLibCheck off) on every export under
//           moduleResolution bundler and node16 (ESM .mts and CJS .cts); @getargus/browser and
//           @getargus/node without @types/react
//   bundle  esbuild bundles of @getargus/browser for the browser: `init` + capture is within its
//           size budget; importing one constant pulls in almost nothing (tree shaking holds)
//   metro   examples/rn-expo installed from the registry, `expo export` for ios and android, the
//           optional modules of @getargus/react-native resolved by Metro (the 0.3.0 defect),
//           the app type-checks; `expo prebuild` with the Rust core off writes no switch, adds no
//           native-core reference; with it on, the switch is written (and the podspec, where
//           CocoaPods exists, vendors exactly the XCFramework)
//
// Results as a Markdown table (stdout and $GITHUB_STEP_SUMMARY); exit 1 on any failure. --spec is
// what users would type after the @: a version (0.8.1-rc.1) or a dist-tag (next).
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { ROOT, kib, must, parseArgs, run } from './lib.mjs';
import { shape } from './probe/capture.mjs';

const args = parseArgs(process.argv.slice(2), { keep: 'bool' });
if (!args.registry || !args.spec) {
  console.error('usage: clean-projects.mjs --registry URL --spec VERSION|TAG [--work DIR] [--only node,types,bundle,metro] [--keep]');
  process.exit(2);
}
const registry = args.registry.endsWith('/') ? args.registry : `${args.registry}/`;
const spec = args.spec;
const only = new Set((args.only ?? 'node,types,bundle,metro').split(','));
const work = path.resolve(args.work ?? fs.mkdtempSync(path.join(os.tmpdir(), 'argus-clean-')));
fs.mkdirSync(work, { recursive: true });
const budgets = JSON.parse(fs.readFileSync(path.join(ROOT, 'scripts/sdk-release/budgets.json'), 'utf8'));
const isNpmjs = /registry\.npmjs\.org/.test(registry);

const results = [];
const record = (project, check, ok, detail = '') => {
  results.push({ project, check, ok, detail });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${project}: ${check}${detail ? ` — ${detail}` : ''}`);
};
const attempt = async (project, check, fn) => {
  try {
    const detail = await fn();
    record(project, check, true, typeof detail === 'string' ? detail : '');
  } catch (e) {
    record(project, check, false, String(e.message ?? e).split('\n').slice(0, 12).join(' | ').slice(0, 1500));
  }
};

const NPM_ENV = { npm_config_audit: 'false', npm_config_fund: 'false', npm_config_update_notifier: 'false', npm_config_package_lock: 'true' };
function project(name, pkg = {}) {
  const dir = path.join(work, name);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify({ name: `argus-clean-${name}`, version: '1.0.0', private: true, ...pkg }, null, 2));
  // Our scope from the registry under test, everything else from the public registry.
  fs.writeFileSync(path.join(dir, '.npmrc'), isNpmjs ? '' : `@getargus:registry=${registry}\n`);
  return dir;
}
const npmInstall = (dir, deps, extra = []) => must('npm', ['install', '--no-audit', '--no-fund', '--prefer-online', ...extra, ...deps], { cwd: dir, env: NPM_ENV, timeoutMs: 900_000 });
const at = (name) => `${name}@${spec}`;

function installedManifest(dir, name) {
  return JSON.parse(fs.readFileSync(path.join(dir, 'node_modules', name, 'package.json'), 'utf8'));
}
function findAll(dir, rel, acc = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (!e.isDirectory() && !e.isSymbolicLink()) continue;
    const p = path.join(dir, e.name);
    if (e.name === 'node_modules') {
      if (fs.existsSync(path.join(p, rel, 'package.json'))) acc.push(path.join(p, rel));
      for (const inner of fs.readdirSync(p, { withFileTypes: true })) {
        if (!inner.isDirectory()) continue;
        const ip = path.join(p, inner.name);
        if (inner.name.startsWith('@')) for (const s of fs.readdirSync(ip)) findAll(path.join(ip, s), rel, acc);
        else findAll(ip, rel, acc);
      }
    }
  }
  return acc;
}
const subpaths = (manifest) => Object.keys(manifest.exports ?? { '.': manifest.main }).filter((k) => k !== './package.json').map((k) => (k === '.' ? manifest.name : `${manifest.name}/${k.slice(2)}`));

// ------------------------------------------------------------------ node

const NODE_PKGS = ['@getargus/core', '@getargus/node', '@getargus/browser', '@getargus/build-tools', '@getargus/react-native'];
let expectedVersion;

async function nodeProject() {
  const dir = project('node', { type: 'commonjs' });
  await attempt('node', `npm install ${NODE_PKGS.map(at).join(' ')} (+ react)`, async () => {
    await npmInstall(dir, [...NODE_PKGS.map(at), 'react@19.2.3']);
    const vs = new Set(NODE_PKGS.map((n) => installedManifest(dir, n).version));
    if (vs.size !== 1) throw new Error(`installed versions differ: ${[...vs]}`);
    expectedVersion = [...vs][0];
    return `installed ${expectedVersion}`;
  });
  if (!expectedVersion) return;
  await attempt('node', 'one copy of @getargus/core, at the same version', async () => {
    const copies = findAll(dir, '@getargus/core');
    if (copies.length !== 1) throw new Error(`${copies.length} copies: ${copies.map((c) => path.relative(dir, c)).join(', ')}`);
    const v = installedManifest(dir, '@getargus/core').version;
    if (v !== expectedVersion) throw new Error(`core is ${v}`);
  });
  for (const name of NODE_PKGS) {
    for (const sub of subpaths(installedManifest(dir, name))) {
      await attempt('node', `ESM import + CJS require: ${sub}`, async () => {
        const esm = await must('node', ['--input-type=module', '-e', `const m = await import(${JSON.stringify(sub)}); console.log(JSON.stringify(Object.keys(m).filter((k) => k !== 'default' && k !== '__esModule').sort()))`], { cwd: dir });
        const cjs = await must('node', ['-e', `const m = require(${JSON.stringify(sub)}); console.log(JSON.stringify(Object.keys(m).filter((k) => k !== 'default' && k !== '__esModule').sort()))`], { cwd: dir });
        const a = JSON.parse(esm.stdout.trim().split('\n').pop());
        const b = JSON.parse(cjs.stdout.trim().split('\n').pop());
        if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`ESM and CJS exports differ: only ESM [${a.filter((x) => !b.includes(x))}], only CJS [${b.filter((x) => !a.includes(x))}]`);
        if (a.length === 0) throw new Error('no exports');
        return `${a.length} exports`;
      });
    }
  }
  await attempt('node', 'argus-build bin runs (npx argus-build --help)', async () => {
    const r = await run('npx', ['--no-install', 'argus-build', '--help'], { cwd: dir });
    if (r.code !== 0 || !/argus-build/.test(r.stdout + r.stderr)) throw new Error(`exit ${r.code}: ${(r.stdout + r.stderr).slice(0, 300)}`);
  });
  // Behaviour: the installed package and the monorepo build send the same thing.
  for (const f of ['capture.mjs', 'node-probe.mjs', 'node-probe.cjs']) fs.copyFileSync(path.join(ROOT, 'scripts/sdk-release/probe', f), path.join(dir, f));
  const probe = async (file, target, cwd) => JSON.parse((await must('node', [file, target], { cwd, timeoutMs: 60_000 })).stdout.trim().split('\n').pop());
  const monorepo = fs.existsSync(path.join(ROOT, 'packages/sdk-node/dist/index.js'))
    ? await probe(path.join(ROOT, 'scripts/sdk-release/probe/node-probe.mjs'), path.join(ROOT, 'packages/sdk-node/dist/index.js'), ROOT).catch((e) => ({ error: e.message }))
    : { error: 'monorepo not built (pnpm --filter ./packages/* build)' };
  for (const [file, label] of [['node-probe.mjs', 'ESM'], ['node-probe.cjs', 'CJS']]) {
    await attempt('node', `Node SDK delivers like the monorepo build (${label})`, async () => {
      if (monorepo.error) throw new Error(`monorepo probe: ${monorepo.error}`);
      const got = await probe(path.join(dir, file), '@getargus/node', dir);
      if (got.sdkVersion !== expectedVersion) throw new Error(`SDK_VERSION is ${got.sdkVersion}`);
      const versions = new Set(got.batches.map((b) => b.batch.sdk?.version));
      if (versions.size !== 1 || !versions.has(expectedVersion)) throw new Error(`batches report sdk.version ${[...versions]}`);
      const norm = (r) => JSON.stringify(shape(r.batches.map((b) => b.batch)).map(JSON.stringify).sort()).split(r.sdkVersion).join('<v>');
      const a = norm(got);
      const b = norm(monorepo);
      if (a !== b) throw new Error(`batches differ from the monorepo build:\ninstalled ${a.slice(0, 600)}\nmonorepo  ${b.slice(0, 600)}`);
      const events = got.batches.reduce((n, b) => n + b.batch.events.length, 0);
      return `${got.batches.length} batch(es), ${events} events, schema_version ${got.batches[0]?.batch.schema_version}`;
    });
  }
}

// ------------------------------------------------------------------ types

const TS = '5.9.3';
async function typesProject() {
  const dir = project('types');
  const pkgs = [...NODE_PKGS, '@getargus/expo'];
  const installed = await attempt('types', `npm install typescript@${TS} @types/node @types/react react + SDKs`, async () => {
    await npmInstall(dir, [...pkgs.map(at), `typescript@${TS}`, '@types/node@24', '@types/react@19', 'react@19.2.3']);
  });
  void installed;
  if (!fs.existsSync(path.join(dir, 'node_modules/typescript'))) return;
  const imports = [];
  for (const name of pkgs) for (const sub of subpaths(installedManifest(dir, name))) imports.push(sub);
  const body = (ext) =>
    [
      ...imports.map((s, i) => `import * as m${i} from '${s}';`),
      `export const all = [${imports.map((_, i) => `m${i}`).join(', ')}];`,
      // A few real call shapes, so a wrong declaration is not hidden behind namespace imports.
      `import { init as initNode, captureException, flush } from '@getargus/node';`,
      `import { init as initBrowser } from '@getargus/browser';`,
      `import { withArgus } from '@getargus/build-tools/next';`,
      `import { isAvailable } from '@getargus/expo';`,
      `const client = initNode({ dsn: 'https://key@argus.example', release: 'x@1' });`,
      `captureException(new Error('x'));`,
      `const done: Promise<boolean> = flush(1000);`,
      `initBrowser({ dsn: 'https://key@argus.example' });`,
      `const cfg = withArgus({ reactStrictMode: true });`,
      `const available: boolean = isAvailable();`,
      `export { client, done, cfg, available };`,
      ext === 'cts' ? '' : '',
    ].join('\n');
  fs.writeFileSync(path.join(dir, 'bundler.ts'), body('ts'));
  fs.writeFileSync(path.join(dir, 'esm.mts'), body('mts'));
  fs.writeFileSync(path.join(dir, 'cjs.cts'), body('cts'));
  const strict = { strict: true, skipLibCheck: false, noEmit: true, target: 'ES2022', lib: ['ES2022', 'DOM'], types: ['node', 'react'], jsx: 'react-jsx' };
  const configs = {
    'tsconfig.bundler.json': { compilerOptions: { ...strict, module: 'ESNext', moduleResolution: 'bundler' }, files: ['bundler.ts'] },
    'tsconfig.node16.json': { compilerOptions: { ...strict, module: 'Node16', moduleResolution: 'Node16' }, files: ['esm.mts', 'cjs.cts'] },
  };
  for (const [file, cfg] of Object.entries(configs)) {
    fs.writeFileSync(path.join(dir, file), JSON.stringify(cfg, null, 2));
    await attempt('types', `tsc ${cfg.compilerOptions.moduleResolution} (${cfg.files.join(', ')}), ${imports.length} entry points`, async () => {
      const r = await run(path.join(dir, 'node_modules/.bin/tsc'), ['-p', file], { cwd: dir });
      if (r.code !== 0) throw new Error((r.stdout + r.stderr).trim());
    });
  }
  // Without React types: a server or a plain browser app must type-check without them.
  const lean = project('types-lean');
  await attempt('types', 'tsc bundler + node16 for @getargus/browser and @getargus/node without @types/react', async () => {
    await npmInstall(lean, [at('@getargus/browser'), at('@getargus/node'), `typescript@${TS}`, '@types/node@24']);
    fs.writeFileSync(path.join(lean, 'a.ts'), `import { init } from '@getargus/browser';\nimport { init as initNode } from '@getargus/node';\nimport * as next from '@getargus/node/next';\ninit({ dsn: 'https://k@h' });\ninitNode({});\nexport { next };\n`);
    fs.writeFileSync(path.join(lean, 'a.mts'), fs.readFileSync(path.join(lean, 'a.ts'), 'utf8'));
    for (const [mod, res, files] of [['ESNext', 'bundler', ['a.ts']], ['Node16', 'Node16', ['a.mts']]]) {
      fs.writeFileSync(path.join(lean, 'tsconfig.json'), JSON.stringify({ compilerOptions: { strict: true, skipLibCheck: false, noEmit: true, target: 'ES2022', lib: ['ES2022', 'DOM'], types: ['node'], module: mod, moduleResolution: res }, files }));
      const r = await run(path.join(lean, 'node_modules/.bin/tsc'), ['-p', 'tsconfig.json'], { cwd: lean });
      if (r.code !== 0) throw new Error(`${res}: ${(r.stdout + r.stderr).trim()}`);
    }
  });
}

// ------------------------------------------------------------------ bundle

const ESBUILD = '0.27.7';
async function bundleProject() {
  const dir = project('bundle');
  await attempt('bundle', `npm install esbuild@${ESBUILD} ${at('@getargus/browser')}`, () => npmInstall(dir, [at('@getargus/browser'), `esbuild@${ESBUILD}`]));
  if (!fs.existsSync(path.join(dir, 'node_modules/esbuild'))) return;
  const esbuild = path.join(dir, 'node_modules/.bin/esbuild');
  const build = async (name, code) => {
    fs.writeFileSync(path.join(dir, `${name}.js`), code);
    await must(esbuild, [`${name}.js`, '--bundle', '--minify', '--format=esm', '--platform=browser', '--target=es2020', `--outfile=out/${name}.js`, '--log-level=error'], { cwd: dir });
    const out = fs.readFileSync(path.join(dir, 'out', `${name}.js`));
    return { bytes: out.length, gzip: zlib.gzipSync(out, { level: 9 }).length, text: out.toString('utf8') };
  };
  const b = budgets.bundles;
  await attempt('bundle', 'browser SDK: init + captureException, minified + gzip, within budget', async () => {
    const r = await build('full', `import { init, captureException } from '@getargus/browser';\ninit({ dsn: 'https://key@argus.example' });\ncaptureException(new Error('x'));\n`);
    sizes.full = r;
    if (r.gzip > b['browser-init'].gzip) throw new Error(`${kib(r.gzip)} gzip, budget ${kib(b['browser-init'].gzip)}`);
    return `${kib(r.bytes)} minified, ${kib(r.gzip)} gzip (budget ${kib(b['browser-init'].gzip)})`;
  });
  await attempt('bundle', 'tree shaking: importing SDK_VERSION alone bundles almost nothing', async () => {
    const r = await build('const', `import { SDK_VERSION } from '@getargus/browser';\nconsole.log(SDK_VERSION);\n`);
    sizes.const = r;
    if (r.bytes > b['browser-constant-only'].bytes) throw new Error(`${r.bytes} bytes minified (budget ${b['browser-constant-only'].bytes}): unused SDK code was not dropped`);
    if (/indexedDB|sendBeacon|XMLHttpRequest/.test(r.text)) throw new Error('collector code is in the bundle');
    return `${r.bytes} bytes minified`;
  });
  await attempt('bundle', 'tree shaking: the React helpers stay out of a non-React bundle', async () => {
    if (!sizes.full) throw new Error('no full bundle');
    const hit = /componentDidCatch|getDerivedStateFromError|from\s*["']react["']|require\(["']react["']\)/.exec(sizes.full.text);
    if (hit) throw new Error(`React code in the bundle of the root entry: ${hit[0]}`);
  });
}
const sizes = {};

// ------------------------------------------------------------------ metro (Expo)

async function metroProject() {
  const dir = path.join(work, 'metro');
  fs.rmSync(dir, { recursive: true, force: true });
  // examples/rn-expo, as a user would have it, minus anything built locally.
  fs.cpSync(path.join(ROOT, 'examples/rn-expo'), dir, { recursive: true, filter: (src) => !/[/\\](node_modules|ios|android|\.expo|dist|\.argus)([/\\]|$)/.test(path.relative(ROOT, src)) });
  const pkg = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
  pkg.dependencies['@getargus/expo'] = spec;
  pkg.dependencies['@getargus/react-native'] = spec;
  pkg.devDependencies['@getargus/build-tools'] = spec;
  fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify(pkg, null, 2));
  fs.writeFileSync(path.join(dir, '.npmrc'), isNpmjs ? '' : `@getargus:registry=${registry}\n`);
  await attempt('metro', 'npm install examples/rn-expo with the SDKs from the registry', () => npmInstall(dir, []));
  if (!fs.existsSync(path.join(dir, 'node_modules/expo'))) return;
  const out = path.join(dir, '.metro-out');
  let exported = 0;
  for (const platform of ['ios', 'android']) {
    await attempt('metro', `expo export --platform ${platform}`, async () => {
      await must('npx', ['expo', 'export', '--platform', platform, '--no-bytecode', '--no-minify', '--dump-sourcemap', '--output-dir', path.join(out, platform)], {
        cwd: dir,
        env: { CI: '1', EXPO_NO_TELEMETRY: '1', EXPO_PUBLIC_ARGUS_DSN: 'http://key@127.0.0.1:8790' },
        timeoutMs: 900_000,
      });
      exported++;
    });
  }
  if (exported === 2)
    await attempt('metro', 'optional modules of @getargus/react-native resolved by Metro (both platforms)', async () => {
      const r = await run('node', [path.join(ROOT, 'scripts/rn-metro-bundle-assert.mjs'), out]);
      if (r.code !== 0) throw new Error(r.stdout.split('\n').filter((l) => l.startsWith('FAIL')).join(' | ') || r.stderr);
      return `${r.stdout.split('\n').filter((l) => l.startsWith('ok')).length} assertions`;
    });
  await attempt('metro', 'the app type-checks against the installed SDKs (tsc --noEmit)', async () => {
    const r = await run('npx', ['tsc', '--noEmit', '-p', 'tsconfig.json'], { cwd: dir, timeoutMs: 300_000 });
    if (r.code !== 0) throw new Error((r.stdout + r.stderr).trim());
  });
  // The config plugin and the Rust core switch, on a real prebuild.
  const expoManifest = installedManifest(dir, '@getargus/expo');
  const hasCore = fs.existsSync(path.join(dir, 'node_modules/@getargus/expo/native-core/manifest.json'));
  const prebuild = async (rustCore) => {
    const app = JSON.parse(fs.readFileSync(path.join(dir, 'app.json'), 'utf8'));
    const entry = app.expo.plugins.find((p) => Array.isArray(p) && p[0] === '@getargus/expo');
    entry[1] = { ...entry[1], rustCore };
    fs.writeFileSync(path.join(dir, 'app.json'), JSON.stringify(app, null, 2));
    fs.rmSync(path.join(dir, 'ios'), { recursive: true, force: true });
    fs.rmSync(path.join(dir, 'android'), { recursive: true, force: true });
    return run('npx', ['expo', 'prebuild', '--no-install', '--clean'], { cwd: dir, env: { CI: '1', EXPO_NO_TELEMETRY: '1', EXPO_NO_GIT_STATUS: '1' }, timeoutMs: 600_000 });
  };
  const podspecVendors = async () => {
    if ((await run('pod', ['--version'])).code !== 0) return undefined;
    // `pod ipc spec` evaluates a podspec from its own directory and takes the nearest directory
    // above it with a Podfile as the installation root, where the podspec reads
    // Podfile.properties.json (as `pod install` does from ios/). Give it that root for the call.
    const podfile = path.join(dir, 'Podfile');
    const props = path.join(dir, 'Podfile.properties.json');
    fs.writeFileSync(podfile, "platform :ios, '16.4'\n");
    fs.copyFileSync(path.join(dir, 'ios/Podfile.properties.json'), props);
    try {
      const r = await run('pod', ['ipc', 'spec', path.join(dir, 'node_modules/@getargus/expo/ArgusObservability.podspec')], { cwd: dir, timeoutMs: 120_000 });
      if (r.code !== 0) throw new Error(`pod ipc spec: ${(r.stdout + r.stderr).slice(-600)}`);
      // CocoaPods may print lines before the JSON (on Linux CI: "[in /tmp/…]"); the spec is the object that
      // starts at the beginning of a line.
      const at = r.stdout.search(/^\{/m);
      if (at < 0) throw new Error(`pod ipc spec printed no JSON: ${r.stdout.slice(0, 300)}`);
      return JSON.parse(r.stdout.slice(at)).vendored_frameworks ?? null;
    } finally {
      fs.rmSync(podfile, { force: true });
      fs.rmSync(props, { force: true });
    }
  };
  await attempt('metro', 'Rust core off (default): prebuild writes no switch, the podspec vendors nothing', async () => {
    const r = await prebuild(false);
    if (r.code !== 0) throw new Error(r.stdout.slice(-800) + r.stderr.slice(-800));
    const gradle = fs.readFileSync(path.join(dir, 'android/gradle.properties'), 'utf8');
    const podProps = JSON.parse(fs.readFileSync(path.join(dir, 'ios/Podfile.properties.json'), 'utf8'));
    if (/argus\.rustCore\s*=\s*true/.test(gradle)) throw new Error('gradle.properties has argus.rustCore=true');
    if (podProps['argus.rustCore']) throw new Error(`Podfile.properties.json has argus.rustCore=${podProps['argus.rustCore']}`);
    const vendored = await podspecVendors();
    if (vendored) throw new Error(`podspec vendors ${JSON.stringify(vendored)} with the core off`);
    return vendored === undefined ? 'switch absent on both platforms (CocoaPods not installed: podspec not evaluated)' : 'switch absent on both platforms; podspec vendors no framework';
  });
  await attempt('metro', `Rust core on: ${hasCore ? 'switch written, podspec vendors the XCFramework' : 'refused, the tarball has no prebuilt core'}`, async () => {
    const r = await prebuild(true);
    if (!hasCore) {
      if (r.code === 0) throw new Error('prebuild succeeded with rustCore: true although the tarball has no native-core/');
      if (!/rustCore is enabled but the prebuilt Rust core/.test(r.stdout + r.stderr)) throw new Error(`failed for another reason: ${(r.stdout + r.stderr).slice(-600)}`);
      return 'the plugin names the missing core';
    }
    if (r.code !== 0) throw new Error(r.stdout.slice(-800) + r.stderr.slice(-800));
    const gradle = fs.readFileSync(path.join(dir, 'android/gradle.properties'), 'utf8');
    const podProps = JSON.parse(fs.readFileSync(path.join(dir, 'ios/Podfile.properties.json'), 'utf8'));
    if (!/argus\.rustCore\s*=\s*true/.test(gradle)) throw new Error('gradle.properties lacks argus.rustCore=true');
    if (podProps['argus.rustCore'] !== 'true') throw new Error('Podfile.properties.json lacks argus.rustCore');
    const vendored = await podspecVendors();
    if (vendored !== undefined && JSON.stringify(vendored) !== JSON.stringify('native-core/ios/ArgusCore.xcframework') && JSON.stringify(vendored) !== JSON.stringify(['native-core/ios/ArgusCore.xcframework']))
      throw new Error(`podspec vendors ${JSON.stringify(vendored)}`);
    return vendored === undefined ? 'switch written (CocoaPods not installed: podspec not evaluated)' : 'switch written; podspec vendors native-core/ios/ArgusCore.xcframework';
  });
  void expoManifest;
}

// ------------------------------------------------------------------ main

try {
  if (only.has('node')) await nodeProject();
  if (only.has('types')) await typesProject();
  if (only.has('bundle')) await bundleProject();
  if (only.has('metro')) await metroProject();
} finally {
  if (!args.keep) fs.rmSync(work, { recursive: true, force: true });
}

const failed = results.filter((r) => !r.ok);
const table = ['| Project | Check | Result |', '|---|---|---|', ...results.map((r) => `| ${r.project} | ${r.check.replace(/\|/g, '\\|')} | ${r.ok ? 'ok' : '**FAIL**'}${r.detail ? `: ${r.detail.replace(/\|/g, '\\|').replace(/\n/g, ' ')}` : ''} |`)].join('\n');
const title = `### Clean projects: @getargus/*@${spec} from ${registry}${expectedVersion ? ` (${expectedVersion})` : ''}`;
console.log(`\n${title}\n\n${table}\n`);
if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${title}\n\n${table}\n\n`);
if (args.sizes) fs.writeFileSync(args.sizes, JSON.stringify({ browserInit: sizes.full && { bytes: sizes.full.bytes, gzip: sizes.full.gzip }, browserConstantOnly: sizes.const && { bytes: sizes.const.bytes } }, null, 2));
if (failed.length || results.length === 0) {
  console.error(`${failed.length} of ${results.length} checks failed`);
  process.exit(1);
}
console.log(`all ${results.length} checks passed`);
