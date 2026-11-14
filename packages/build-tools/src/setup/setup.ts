/**
 * `argus-build setup`: turns the gaps discovery found into changes, shows them as a diff, applies
 * them (only inside the app directory), records every applied change so `--undo` restores the
 * files byte for byte, and changes nothing on a second run. A config whose shape it cannot read
 * is never edited: the manual step is printed instead.
 */
import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { mkdirSync, readdirSync, rmdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { discover, INSTANCE_FIX, isTestFile, TOOL_VERSION, type AppReport } from './discover';
import { unifiedDiff } from './diff';
import {
  addArgusMetaToLayout,
  addExpoPlugin,
  addFlagToScript,
  addPackageScript,
  addTrpcOnError,
  appendLines,
  instrumentWorkers,
  prependSideEffectImport,
  relativeSpecifier,
  wrapConfigExport,
  type EditResult,
} from './edit';
import { isDir, isFile, isInside, readJson, readText, rel } from './fsx';
import * as tpl from './templates';
import { readWorkspace, type PackageManagerName } from './workspace';

export type Preset = 'next-trpc' | 'node-bullmq' | 'expo-router';
export const PRESETS: Record<Preset, string> = {
  'next-trpc': 'Next.js (App Router) + tRPC: server, Edge and browser capture, withArgus (build identity + source map upload), tRPC onError',
  'node-bullmq': 'Node service + BullMQ: init first in every service entry, instrumented workers, in-process source maps',
  'expo-router': 'Expo Router: JS init in the root layout, @getargus/expo config plugin, withArgus in metro.config, upload script',
};

export interface SetupOptions {
  /** The app directory (one package of a workspace, or a single app). */
  dir: string;
  preset?: Preset;
  /** Next: where the browser gets its DSN. `runtime` (default): <meta> from ARGUS_BROWSER_DSN; `build`: NEXT_PUBLIC_ARGUS_DSN. */
  browserDsn?: 'runtime' | 'build';
  /** Next: add the 404-unless-ARGUS_VERIFY=1 check route and page that `argus-build verify` uses. */
  withVerifyRoute?: boolean;
  /** Node: also connect these script entry points (relative to the app). */
  entries?: string[];
  /** tRPC procedures the user chose as critical flows (printed as a manual step; nothing is guessed). */
  flows?: string[];
  /** Install missing packages with the project's package manager. Default true. */
  install?: boolean;
  /** A directory of packed `@getargus/*` tarballs to install instead of the registry versions. */
  packagesFrom?: string;
}

export interface FileChange {
  /** Relative to the app directory. */
  path: string;
  before: string | null;
  after: string;
  summary: string;
}

export interface ManualStep {
  file?: string;
  summary: string;
  why: string;
  snippet: string;
}

export interface InstallStep {
  packages: { name: string; spec: string; dev: boolean }[];
  commands: string[][];
  cwd: string;
  /** The lockfile the package manager will rewrite (journaled so `--undo` can put it back). */
  lockfile: string | undefined;
}

export interface SetupPlan {
  appDir: string;
  root: string;
  app: string;
  preset: Preset;
  changes: FileChange[];
  manual: ManualStep[];
  ok: string[];
  install: InstallStep | undefined;
  notes: string[];
}

/** Pending file contents: edits of one plan compose on the same file. */
class Draft {
  private readonly files = new Map<string, { before: string | null; after: string; summaries: string[] }>();
  constructor(private readonly appDir: string) {}

  read(path: string): string | undefined {
    const f = this.files.get(path);
    if (f) return f.after;
    return readText(join(this.appDir, path));
  }

  write(path: string, content: string, summary: string): void {
    const abs = resolve(this.appDir, path);
    if (!isInside(this.appDir, abs)) throw new Error(`refusing to write outside the app: ${path}`);
    const f = this.files.get(path);
    if (f) {
      f.after = content;
      f.summaries.push(summary);
    } else this.files.set(path, { before: readText(abs) ?? null, after: content, summaries: [summary] });
  }

  changes(): FileChange[] {
    return [...this.files.entries()].filter(([, f]) => f.before !== f.after).map(([path, f]) => ({ path, before: f.before, after: f.after, summary: f.summaries.join('; ') }));
  }
}

function selectApp(dir: string): { app: AppReport; root: string } {
  const report = discover({ dir });
  const abs = resolve(dir);
  const exact = report.apps.find((a) => resolve(report.root, a.path) === abs);
  if (exact) return { app: exact, root: report.root };
  if (report.apps.length === 1 && report.workspace.kind === 'single') return { app: report.apps[0]!, root: report.root };
  if (report.apps.length === 0) throw new Error(`no app found in ${abs} (a Next.js, Expo / React Native or Node service package)`);
  throw new Error(`${abs} holds ${report.apps.length} apps; run setup for one of them with --dir: ${report.apps.map((a) => a.path).join(', ')}`);
}

const PRESET_FOR: Record<AppReport['kind'], Preset> = { next: 'next-trpc', 'node-service': 'node-bullmq', expo: 'expo-router', 'react-native': 'expo-router' };

export function planSetup(options: SetupOptions): SetupPlan {
  const { app, root } = selectApp(options.dir);
  const appDir = resolve(root, app.path);
  const preset = options.preset ?? PRESET_FOR[app.kind];
  const expected: Record<Preset, AppReport['kind'][]> = { 'next-trpc': ['next'], 'node-bullmq': ['node-service'], 'expo-router': ['expo'] };
  if (!expected[preset].includes(app.kind)) throw new Error(`preset ${preset} is for ${expected[preset].join('/')} apps; ${app.path} is ${app.kind}`);
  const plan: SetupPlan = { appDir, root, app: app.path, preset, changes: [], manual: [], ok: [], install: undefined, notes: [] };
  const draft = new Draft(appDir);
  const pkg = (readJson(join(appDir, 'package.json')) ?? {}) as { type?: string; scripts?: Record<string, string> };
  const ts = app.language === 'typescript';
  const fromRoot = (p: string): string => resolve(root, p);
  const inApp = (p: string): string => rel(appDir, fromRoot(p));

  const edit = (path: string, result: EditResult, summary: string, manualSummary = summary): void => {
    if (result.kind === 'edit') draft.write(path, result.content, summary);
    else if (result.kind === 'unchanged') plan.ok.push(`${path}: ${result.why}`);
    else plan.manual.push({ file: path, summary: manualSummary, why: result.why, snippet: result.manual });
  };
  const create = (path: string, content: string, summary: string): void => {
    if (draft.read(path) !== undefined) plan.ok.push(`${path}: exists`);
    else draft.write(path, content, summary);
  };

  // Ignore the tool's own state (journal) and Metro's generated files.
  edit('.gitignore', appendLines(draft.read('.gitignore'), ['.argus/'], '# Argus: generated files and the setup journal'), 'ignore .argus/');

  const deps: { name: string; dev: boolean }[] = [];
  const have = new Set(app.argus.packages.map((p) => p.name));
  const want = (name: string, dev = false): void => {
    if (!have.has(name) && !deps.some((d) => d.name === name)) deps.push({ name, dev });
  };

  if (preset === 'next-trpc') {
    want('@getargus/node');
    want('@getargus/browser');
    want('@getargus/build-tools');
    const srcDir = isDir(join(appDir, 'src/app')) && !isDir(join(appDir, 'app'));
    const base = srcDir ? 'src/' : '';
    const ext = ts ? 'ts' : 'js';
    const runtimeDsn = (options.browserDsn ?? 'runtime') === 'runtime';

    const server = app.entryPoints.find((e) => e.id === 'next:server')!;
    if (!server.file) create(`${base}instrumentation.${ext}`, tpl.nextInstrumentation(ts), 'server + Edge capture: register() and onRequestError');
    else if (server.connected === 'yes') plan.ok.push(`${inApp(server.file)}: Argus is initialised there`);
    else plan.manual.push({ file: inApp(server.file), summary: 'server capture', why: 'the file exists and is not Argus-wired; it is not rewritten', snippet: tpl.nextInstrumentation(ts) });

    const browser = app.entryPoints.find((e) => e.id === 'next:browser')!;
    if (browser.connected === 'yes') plan.ok.push(`browser: ${browser.reason}`);
    else if (!browser.file) create(`${base}instrumentation-client.${ext}`, tpl.nextInstrumentationClient(runtimeDsn), 'browser capture: initClient()');
    else plan.manual.push({ file: inApp(browser.file), summary: 'browser capture', why: 'the file exists and is not Argus-wired; it is not rewritten', snippet: tpl.nextInstrumentationClient(runtimeDsn) });
    const v = app.build.next?.nextVersion?.split('.').map(Number);
    if (v && (v[0]! < 15 || (v[0] === 15 && v[1]! < 3))) plan.notes.push(`Next ${app.build.next!.nextVersion} does not load instrumentation-client (15.3+): import it from your earliest client entry.`);
    if (v && (v[0]! < 15 || (v[0] === 15 && v[1]! < 4))) plan.notes.push(`Next ${app.build.next!.nextVersion} has no post-compile hook (15.4+): run \`argus-build upload next --delete-maps\` after \`next build\`.`);

    const cfgFile = app.build.next?.file;
    if (!cfgFile) create('next.config.mjs', tpl.nextConfigFile(), 'build identity + source map upload: withArgus()');
    else edit(cfgFile, wrapConfigExport(join(appDir, cfgFile), draft.read(cfgFile) ?? '', '@getargus/build-tools/next', { allowFunction: true, pkgType: pkg.type }), 'wrap the exported config with withArgus() (outermost)', 'wrap next.config with withArgus');

    if (runtimeDsn) {
      const layout = ['tsx', 'jsx', 'js', 'ts'].map((e) => `${base}app/layout.${e}`).find((f) => isFile(join(appDir, f)));
      if (!layout) plan.manual.push({ summary: 'runtime browser DSN', why: 'no root app/layout found', snippet: "<head>{argusMetaTags().map((m) => <meta key={m.name} name={m.name} content={m.content} />)}</head>" });
      else {
        edit(layout, addArgusMetaToLayout(join(appDir, layout), draft.read(layout) ?? ''), 'runtime browser DSN: render argusMetaTags() into <head>', 'runtime browser DSN');
        plan.notes.push('Runtime DSN: pages rendered per request carry ARGUS_BROWSER_DSN from the server; pages prerendered at build time carry what the build environment had, so keep NEXT_PUBLIC_ARGUS_DSN as the fallback for them (or render the layout dynamically).');
      }
    }
    // A CSP the app sets itself: the browser refuses every send to an origin connect-src leaves out,
    // with an error the page cannot tell from offline (the SDK reports it as csp_blocked).
    const cspFile = [cfgFile, ...['middleware', 'src/middleware'].flatMap((m) => ['ts', 'js', 'mjs'].map((e) => `${m}.${e}`))]
      .filter((f): f is string => !!f)
      .find((f) => /content-security-policy/i.test(draft.read(f) ?? ''));
    if (cspFile) plan.notes.push(`${cspFile} sets a Content-Security-Policy: add the Argus origin to connect-src, or every browser send is refused. \`argusConnectSrc()\` (@getargus/node/next-edge, usable in middleware) returns it from the runtime DSN; \`argus-build doctor --app-url <page>\` checks the policy a page really sends.`);

    for (const ad of app.trpc?.adapters ?? []) {
      const abs = fromRoot(ad.file);
      if (isTestFile(ad.file)) continue;
      if (ad.onError === 'argus') {
        plan.ok.push(`${ad.file}: tRPC onError reports to Argus`);
        continue;
      }
      if (!isInside(appDir, abs)) {
        plan.manual.push({ file: ad.file, summary: `tRPC errors (${ad.fn})`, why: `the adapter lives outside this app (${ad.file}); setup only writes inside ${app.path}`, snippet: "import { createTrpcOnError } from '@getargus/node/trpc';\n// adapter options:\nonError: createTrpcOnError(),   // or call it from your existing onError" });
        continue;
      }
      const p = rel(appDir, abs);
      edit(p, addTrpcOnError(abs, draft.read(p) ?? '', ad.line, pkg.type), `tRPC: report procedure errors (onError: createTrpcOnError())`, `tRPC errors (${ad.fn})`);
    }

    const clients = app.build.next?.dataClients;
    if (clients && clients.modules.length > 0) plan.notes.push(nextDataClientsNote(clients));

    edit(
      '.env.example',
      appendLines(draft.read('.env.example'), [
        'ARGUS_DSN=',
        ...(runtimeDsn ? ['ARGUS_BROWSER_DSN='] : []),
        'NEXT_PUBLIC_ARGUS_DSN=',
        'ARGUS_ENVIRONMENT=',
        'ARGUS_RELEASE=',
        'ARGUS_URL=',
        'ARGUS_UPLOAD_KEY=',
      ], '# Argus. DSN = https://<ingest key>@<host> (public). ARGUS_URL + ARGUS_UPLOAD_KEY only where `next build` runs (CI); never NEXT_PUBLIC_.'),
      'list the Argus variables (names only)',
    );

    if (options.withVerifyRoute) {
      create(`${base}app/api/argus-verify/route.${ext}`, tpl.verifyRoute(ts), 'verification: server error route (404 unless ARGUS_VERIFY=1)');
      create(`${base}app/argus-verify/page.${ts ? 'tsx' : 'jsx'}`, tpl.verifyPage(), 'verification: page (404 unless ARGUS_VERIFY=1)');
      create(`${base}app/argus-verify/verify-client.${ts ? 'tsx' : 'jsx'}`, tpl.verifyClient(), 'verification: browser error linked to the server request');
    }
  }

  // Node services and BullMQ workers: their own preset, and also a Next app's worker entries.
  const hasServices = app.entryPoints.some((e) => e.kind === 'process' && e.role === 'service') || (app.bullmq?.workers.length ?? 0) > 0;
  if (preset === 'node-bullmq' || (preset === 'next-trpc' && hasServices)) {
    want('@getargus/node');
    const services = app.entryPoints.filter((e) => e.kind === 'process' && (e.role === 'service' || (options.entries ?? []).some((x) => resolve(appDir, x) === fromRoot(e.file!))));
    for (const x of options.entries ?? []) if (!app.entryPoints.some((e) => e.file && fromRoot(e.file) === resolve(appDir, x))) plan.manual.push({ file: x, summary: 'connect an entry point', why: 'discovery did not find it as an entry point of this app', snippet: "import './argus';" });
    // One init module per app: reuse the one connected entries already load.
    const existing = app.argus.initSites.find((s) => s.runtime === 'node' && s.placement !== 'in-function' && !isTestFile(s.file));
    let initFile = existing ? fromRoot(existing.file) : undefined;
    if (!initFile && services.some((e) => e.connected !== 'yes')) {
      const first = services.find((e) => e.connected !== 'yes');
      const entryDir = first ? rel(appDir, dirname(fromRoot(first.file!))) : '.';
      const dir = isDir(join(appDir, 'src')) && !entryDir.startsWith('..') && (entryDir === 'src' || entryDir.startsWith('src/')) ? entryDir : entryDir === '.' ? (isDir(join(appDir, 'src')) ? 'src' : '.') : entryDir;
      const module: 'esm' | 'cjs' = ts || pkg.type === 'module' ? 'esm' : 'cjs';
      const name = `${dir === '.' ? '' : `${dir}/`}argus.${ts ? 'ts' : module === 'esm' && pkg.type !== 'module' ? 'mjs' : 'js'}`;
      create(name, tpl.nodeInit(module), 'init() from the environment');
      initFile = join(appDir, name);
    }
    // Workers first: their edits use the line numbers discovery saw, before an import shifts them.
    // BullMQ workers: the factory once, else each `new Worker`.
    const byFile = new Map<string, number[]>();
    for (const f of app.bullmq?.factories ?? []) if (!f.instrumented && !isTestFile(f.file)) byFile.set(f.file, [...(byFile.get(f.file) ?? []), f.line]);
    for (const w of app.bullmq?.workers ?? []) if (!w.via && !w.instrumentWorker && !w.wrapProcessor && !isTestFile(w.file)) byFile.set(w.file, [...(byFile.get(w.file) ?? []), w.line]);
    for (const [file, lines] of byFile) {
      const abs = fromRoot(file);
      if (!isInside(appDir, abs)) {
        plan.manual.push({ file, summary: 'BullMQ worker instrumentation', why: 'outside this app', snippet: 'instrumentWorker(worker);' });
        continue;
      }
      const p = rel(appDir, abs);
      const r = instrumentWorkers(abs, draft.read(p) ?? '', lines, pkg.type);
      edit(p, r, `BullMQ: wrapProcessor + instrumentWorker (${lines.length} worker${lines.length > 1 ? 's' : ''})`, 'BullMQ worker instrumentation');
      if (r.kind === 'edit' && r.manualLines?.length) plan.manual.push({ file: p, summary: 'BullMQ workers at lines ' + r.manualLines.join(', '), why: 'not assigned to a variable or returned', snippet: 'instrumentWorker(worker);' });
    }
    for (const e of services) {
      if (e.connected === 'yes') {
        plan.ok.push(`${e.file}: connected (${e.reason})`);
        continue;
      }
      const abs = fromRoot(e.file!);
      if (!isInside(appDir, abs)) continue;
      const p = rel(appDir, abs);
      const source = draft.read(p) ?? '';
      edit(p, prependSideEffectImport(abs, source, relativeSpecifier(abs, initFile!, source), pkg.type), 'load the Argus init module first', `connect ${p}`);
    }
    // Compiled output needs its maps: node maps frames in the process with --enable-source-maps.
    for (const e of services) {
      for (const via of e.via) {
        const m = /^scripts\.(.+)$/.exec(via);
        if (!m || !/\(built from /.test(e.reason) || !(e.runner ?? '').includes('node')) continue;
        const cmd = pkg.scripts?.[m[1]!] ?? '';
        if (!/(^|\s)node\s/.test(cmd)) continue;
        edit('package.json', addFlagToScript(draft.read('package.json') ?? '', m[1]!, 'node', '--enable-source-maps'), `scripts.${m[1]}: node --enable-source-maps (stack frames point at the TypeScript sources)`);
        const tsconfig = readJson(join(appDir, 'tsconfig.json')) as { compilerOptions?: { sourceMap?: boolean; inlineSourceMap?: boolean } } | undefined;
        if (ts && !tsconfig?.compilerOptions?.sourceMap && !tsconfig?.compilerOptions?.inlineSourceMap) plan.manual.push({ file: 'tsconfig.json', summary: 'emit source maps', why: 'tsconfig.json is not edited by this tool (comments and `extends` make it a hand-kept file)', snippet: '"compilerOptions": { "sourceMap": true }' });
      }
    }
    edit('.env.example', appendLines(draft.read('.env.example'), ['ARGUS_DSN=', 'ARGUS_ENVIRONMENT=', 'ARGUS_RELEASE='], '# Argus. DSN = https://<ingest key>@<host>. Without it the SDK is a no-op.'), 'list the Argus variables (names only)');
    if (services.length === 0) plan.notes.push('No service entry point (start / dev / Dockerfile) was found; pass --entry <file>.');
  }

  if (preset === 'expo-router') {
    want('@getargus/react-native');
    want('@getargus/expo');
    want('@getargus/build-tools', true);
    const expo = app.build.expo!;
    const listed = expo.plugins?.includes('@getargus/expo') || expo.dynamicAddsArgusPlugin;
    if (listed) plan.ok.push('@getargus/expo config plugin: listed');
    else if (expo.dynamicFile && expo.dynamicShape !== 'function' && expo.dynamicShape !== 'function-declaration')
      plan.manual.push({ file: expo.dynamicFile, summary: 'native crash module config plugin', why: `${expo.dynamicFile} exports a ${expo.dynamicShape}; its plugins are not edited`, snippet: 'plugins: [ …, "@getargus/expo" ]' });
    else if (expo.dynamicFile && expo.dynamicKeepsPlugins !== true)
      plan.manual.push({ file: expo.dynamicFile, summary: 'native crash module config plugin', why: `${expo.dynamicFile} is a function that ${expo.dynamicKeepsPlugins === false ? 'sets its own plugins' : 'could not be shown to keep app.json plugins'}, so an app.json entry might not reach Expo`, snippet: 'plugins: [ …, "@getargus/expo" ]' });
    else if (!expo.appJson) plan.manual.push({ summary: 'native crash module config plugin', why: 'no app.json', snippet: '"plugins": ["@getargus/expo"]' });
    else edit('app.json', addExpoPlugin(draft.read('app.json') ?? '', '@getargus/expo'), 'native crash capture: add the @getargus/expo config plugin', 'Expo config plugin');

    const metro = app.build.metro!;
    if (!metro.file) create('metro.config.js', tpl.metroConfigFile(), 'artifact set id in the bundle: withArgus(getDefaultConfig())');
    else edit(metro.file, wrapConfigExport(join(appDir, metro.file), draft.read(metro.file) ?? '', '@getargus/build-tools/metro', { allowFunction: false, pkgType: pkg.type }), 'wrap the exported Metro config with withArgus()', 'wrap metro.config with withArgus');

    const js = app.entryPoints.find((e) => e.id === 'expo:js')!;
    if (js.connected === 'yes') plan.ok.push(`JS: ${js.reason}`);
    else if (!js.file) plan.manual.push({ summary: 'JS init', why: js.reason, snippet: "import './src/argus';  // first line of the entry module" });
    else {
      const srcDir = isDir(join(appDir, 'src')) ? 'src/' : '';
      const name = `${srcDir}argus.${ts ? 'ts' : 'js'}`;
      create(name, tpl.reactNativeInit(), 'init() for JS errors, rejections and native crash reports');
      const abs = fromRoot(js.file);
      const p = rel(appDir, abs);
      const source = draft.read(p) ?? '';
      edit(p, prependSideEffectImport(abs, source, relativeSpecifier(abs, join(appDir, name), source), pkg.type), 'load the Argus init module first', `connect ${p}`);
    }
    // Native builds upload their own symbols (the @getargus/expo plugin's Xcode phase / Gradle
    // task); EAS confirms it after the build, OTA publishes go through argus-build eas-update.
    edit('package.json', addPackageScript(draft.read('package.json') ?? '', 'eas-build-on-success', 'argus-build eas-build-hook'), 'scripts["eas-build-on-success"]: EAS confirms (or retries) the symbol upload of every build');
    edit('package.json', addPackageScript(draft.read('package.json') ?? '', 'argus:update', 'argus-build eas-update --platform all --'), 'scripts["argus:update"]: publish an OTA update with its own artifact set ids and upload its maps (`npm run argus:update -- --branch production --environment production`)');
    edit(
      '.env.example',
      appendLines(draft.read('.env.example'), ['EXPO_PUBLIC_ARGUS_DSN=', 'ARGUS_URL=', 'ARGUS_UPLOAD_KEY=', 'ARGUS_SYMBOL_UPLOAD='], '# Argus. EXPO_PUBLIC_ARGUS_DSN is inlined into the bundle (public ingest key). ARGUS_URL + ARGUS_UPLOAD_KEY only in the build environment (EAS: environment variables, the key with secret visibility); ARGUS_SYMBOL_UPLOAD=required fails builds whose symbols cannot be uploaded.'),
      'list the Argus variables (names only)',
    );
    plan.notes.push('Native crash capture needs a development or release build (`expo prebuild` / EAS), not Expo Go.');
    plan.notes.push('Every Release build (expo run:* --configuration/--variant release, EAS Build) gets its own artifact set id and uploads its dSYMs / R8 mapping / .so / Hermes map itself when ARGUS_URL and ARGUS_UPLOAD_KEY are set in the build environment. OTA: `npm run argus:update -- <eas update args>`.');
  }

  for (const f of options.flows ?? []) {
    const proc = app.trpc?.procedures.find((p) => p.path === f);
    if (!proc) plan.manual.push({ summary: `flow ${f}`, why: 'no such tRPC procedure was found', snippet: '' });
    else plan.manual.push({ file: proc.file, summary: `critical flow ${f} (you chose it)`, why: `instrumenting business logic is left to you: wrap the procedure body at ${proc.file}:${proc.line}`, snippet: tpl.flowSnippet(f) });
  }
  if (app.flowSuggestions.length && !(options.flows ?? []).length) plan.notes.push(`Flow suggestions (guesses from names, nothing applied): ${app.flowSuggestions.map((f) => f.procedure).join(', ')}. Choose with --flow <procedure>.`);

  plan.changes = draft.changes();
  if (deps.length) plan.install = installStep(appDir, root, deps, options.packagesFrom);
  return plan;
}

/* ----------------------------------------------------------------------------- install */

/**
 * Where a Next app instruments its data clients: on the instance, in the module that creates it.
 * Next bundles instrumentation.ts apart from the route handlers, so a class or module patched
 * there may not be the copy the routes load.
 */
function nextDataClientsNote(c: NonNullable<NonNullable<AppReport['build']['next']>['dataClients']>): string {
  const per: Record<string, string> = { postgres: 'instrumentPostgres', ioredis: 'instrumentRedis', pg: 'instrumentPg', bullmq: 'instrumentBullmq' };
  const sub: Record<string, string> = { postgres: 'postgres', ioredis: 'redis', pg: 'pg', bullmq: 'bullmq' };
  const lines = c.modules.map((m) => `\`${INSTANCE_FIX[per[m]!]}\` (@getargus/node/${sub[m]})`);
  const found = c.patchedInInstrumentation.length ? ` Found in instrumentation: ${c.patchedInInstrumentation.map((p) => `${p.call} at ${p.file}:${p.line}`).join(', ')}.` : '';
  return `Data clients (${c.modules.join(', ')}): instrument each client where it is created, in the module that creates it — ${lines.join(', ')}; one line there covers every route (and every app) that imports it. Not from instrumentation.ts: Next bundles it apart from the route handlers (webpack layers, serverExternalPackages), so a class- or module-level patch there (\`instrumentRedis(Redis)\`, \`instrumentBullmq(bullmq)\`) may patch a copy of the module the routes do not use.${found}`;
}

function installStep(appDir: string, root: string, deps: { name: string; dev: boolean }[], packagesFrom: string | undefined): InstallStep {
  const ws = readWorkspace(appDir);
  const pm: PackageManagerName = ws.packageManager?.name ?? 'npm';
  const tarballs = new Map<string, string>();
  if (packagesFrom) {
    for (const f of readdirSync(resolve(packagesFrom))) {
      const m = /^getargus-(.+)-\d+\.\d+\.\d+.*\.tgz$/.exec(f);
      if (m) tarballs.set(`@getargus/${m[1]}`, resolve(packagesFrom, f));
    }
    // Packed SDKs depend on @getargus/core at their own version, which a registry may not have yet.
    if (tarballs.has('@getargus/core') && !deps.some((d) => d.name === '@getargus/core')) deps = [...deps, { name: '@getargus/core', dev: false }];
  }
  const packages = deps.map((d) => {
    const t = tarballs.get(d.name);
    if (packagesFrom && !t) throw new Error(`--packages-from ${packagesFrom} has no tarball for ${d.name}`);
    return { name: d.name, spec: t ?? `${d.name}@^${TOOL_VERSION}`, dev: d.dev };
  });
  const verb: Record<PackageManagerName, string[]> = { npm: ['npm', 'install'], pnpm: ['pnpm', 'add'], yarn: ['yarn', 'add'], bun: ['bun', 'add'] };
  const devFlag: Record<PackageManagerName, string> = { npm: '--save-dev', pnpm: '--save-dev', yarn: '--dev', bun: '--dev' };
  const commands: string[][] = [];
  const prod = packages.filter((p) => !p.dev).map((p) => p.spec);
  const dev = packages.filter((p) => p.dev).map((p) => p.spec);
  if (prod.length) commands.push([...verb[pm], ...prod]);
  if (dev.length) commands.push([...verb[pm], devFlag[pm], ...dev]);
  const lock = ws.packageManager?.lockfile ? join(ws.root, ws.packageManager.lockfile) : isFile(join(appDir, 'package-lock.json')) ? join(appDir, 'package-lock.json') : undefined;
  return { packages, commands, cwd: appDir, lockfile: lock ?? (pm === 'npm' ? join(ws.root, 'package-lock.json') : undefined) };
}

/* ----------------------------------------------------------------------------- journal, apply, undo */

interface JournalEntry {
  path: string;
  /** null: the file did not exist (undo deletes it). */
  before: string | null;
  afterSha256: string | null;
}

interface JournalRun {
  id: string;
  at: string;
  preset: Preset;
  tool: string;
  files: JournalEntry[];
  /** Directories this run created (removed again by undo when empty). */
  dirs: string[];
}

const JOURNAL = '.argus/setup/journal.json';
const sha = (s: string): string => createHash('sha256').update(s).digest('hex');

function readJournal(appDir: string): { runs: JournalRun[] } {
  const j = readJson(join(appDir, JOURNAL)) as { runs?: JournalRun[] } | undefined;
  return { runs: Array.isArray(j?.runs) ? j.runs : [] };
}

function writeJournal(appDir: string, journal: { runs: JournalRun[] }): void {
  mkdirSync(join(appDir, '.argus/setup'), { recursive: true });
  writeFileSync(join(appDir, JOURNAL), `${JSON.stringify({ note: 'Written by argus-build setup; `argus-build setup --undo` restores the files of the last run from here.', ...journal }, null, 2)}\n`);
}

export interface ApplyResult {
  written: string[];
  installed: boolean;
  runId: string | undefined;
}

export interface ApplyOptions {
  /** Runs a command; default spawnSync with inherited output. Exposed for tests. */
  exec?: (argv: string[], cwd: string) => number;
  /** Install the plan's packages. Default true when the plan has an install step. */
  install?: boolean;
}

const defaultExec = (argv: string[], cwd: string): number => spawnSync(argv[0]!, argv.slice(1), { cwd, stdio: 'inherit', shell: process.platform === 'win32' }).status ?? 1;

export function applySetup(plan: SetupPlan, opts: ApplyOptions = {}): ApplyResult {
  const install = plan.install && opts.install !== false ? plan.install : undefined;
  if (plan.changes.length === 0 && !install) return { written: [], installed: false, runId: undefined };
  const run: JournalRun = { id: randomUUID(), at: new Date().toISOString(), preset: plan.preset, tool: TOOL_VERSION, files: [], dirs: [] };
  const record = (absPath: string): JournalEntry => {
    const e: JournalEntry = { path: absPath, before: readText(absPath) ?? null, afterSha256: null };
    run.files.push(e);
    return e;
  };
  // Everything is validated before the first write.
  for (const c of plan.changes) if (!isInside(plan.appDir, resolve(plan.appDir, c.path))) throw new Error(`refusing to write outside the app: ${c.path}`);
  for (const c of plan.changes) {
    const abs = resolve(plan.appDir, c.path);
    const current = readText(abs) ?? null;
    if (current !== c.before) throw new Error(`${c.path} changed since the plan was made; run setup again`);
  }
  const written: string[] = [];
  const entries = new Map<string, JournalEntry>();
  for (const c of plan.changes) {
    const abs = resolve(plan.appDir, c.path);
    const e = record(abs);
    entries.set(abs, e);
    let d = dirname(abs);
    const created: string[] = [];
    while (!isDir(d) && isInside(plan.appDir, d)) {
      created.push(d);
      d = dirname(d);
    }
    mkdirSync(dirname(abs), { recursive: true });
    run.dirs.push(...created);
    writeFileSync(abs, c.after);
    written.push(c.path);
  }
  let installed = false;
  if (install) {
    const pkgPath = join(plan.appDir, 'package.json');
    const touched = [pkgPath, ...(install.lockfile ? [install.lockfile] : [])];
    for (const p of touched) if (!entries.has(p)) entries.set(p, record(p));
    const exec = opts.exec ?? defaultExec;
    for (const argv of install.commands) {
      const code = exec(argv, install.cwd);
      if (code !== 0) {
        finish();
        throw new Error(`\`${argv.join(' ')}\` failed (exit ${code}); the files written so far are journaled: \`argus-build setup --undo\` restores them`);
      }
    }
    installed = true;
  }
  finish();
  return { written, installed, runId: run.id };

  function finish(): void {
    for (const e of run.files) {
      const now = readText(e.path);
      e.afterSha256 = now === undefined ? null : sha(now);
    }
    const journal = readJournal(plan.appDir);
    journal.runs.push(run);
    writeJournal(plan.appDir, journal);
  }
}

export interface UndoResult {
  restored: string[];
  deleted: string[];
  skipped: { path: string; why: string }[];
  runId: string | undefined;
}

/** Restores the files of the last applied run, unless a file was changed after it (then it is left alone and reported). */
export function undoSetup(dir: string): UndoResult {
  const appDir = resolve(dir);
  const journal = readJournal(appDir);
  const run = journal.runs.pop();
  const out: UndoResult = { restored: [], deleted: [], skipped: [], runId: run?.id };
  if (!run) return out;
  for (const e of [...run.files].reverse()) {
    const now = readText(e.path);
    const nowSha = now === undefined ? null : sha(now);
    if (nowSha !== e.afterSha256) {
      out.skipped.push({ path: e.path, why: 'changed after setup wrote it; restore it by hand from .argus/setup/journal.json' });
      continue;
    }
    if (e.before === null) {
      if (now !== undefined) rmSync(e.path);
      out.deleted.push(e.path);
    } else {
      writeFileSync(e.path, e.before);
      out.restored.push(e.path);
    }
  }
  for (const d of [...run.dirs].sort((a, b) => b.length - a.length)) {
    try {
      if (readdirSync(d).length === 0) rmdirSync(d);
    } catch {
      /* already gone */
    }
  }
  if (out.skipped.length > 0) journal.runs.push(run);
  if (journal.runs.length === 0) {
    rmSync(join(appDir, JOURNAL), { force: true });
    for (const d of ['.argus/setup', '.argus']) {
      try {
        if (readdirSync(join(appDir, d)).length === 0) rmdirSync(join(appDir, d));
      } catch {
        /* not there */
      }
    }
  } else writeJournal(appDir, journal);
  return out;
}

/* ----------------------------------------------------------------------------- rendering */

export function renderPlan(plan: SetupPlan, mode: 'dry-run' | 'applied' | 'preview', diffs = true): string {
  const out: string[] = [`Argus setup — ${plan.app} (preset ${plan.preset}: ${PRESETS[plan.preset]})`, ''];
  if (plan.changes.length === 0 && !plan.install) out.push('Nothing to change: everything this preset sets up is in place.');
  for (const c of plan.changes) {
    out.push(`${mode === 'applied' ? (c.before === null ? 'created ' : 'modified') : c.before === null ? 'create  ' : 'modify  '}  ${c.path} — ${c.summary}`);
    if (diffs) out.push('', unifiedDiff(c.path, c.before ?? undefined, c.after).split('\n').map((l) => `    ${l}`).join('\n'), '');
  }
  if (plan.install) out.push(`${mode === 'applied' ? 'installed' : 'install '}  ${plan.install.packages.map((p) => `${p.name}${p.dev ? ' (dev)' : ''}`).join(', ')}`, ...plan.install.commands.map((c) => `    $ ${c.map((w) => (/\s/.test(w) ? `'${w}'` : w)).join(' ')}`), '');
  if (plan.ok.length) out.push('already in place:', ...plan.ok.map((o) => `  ok  ${o}`), '');
  if (plan.manual.length) {
    out.push('left to you (not edited automatically):');
    for (const m of plan.manual) out.push(`  manual  ${m.file ? `${m.file}: ` : ''}${m.summary} — ${m.why}`, ...(m.snippet ? ['', m.snippet.split('\n').map((l) => `      ${l}`).join('\n'), ''] : []));
  }
  if (plan.notes.length) out.push('notes:', ...plan.notes.map((n) => `  - ${n}`));
  if (mode === 'dry-run') out.push('', 'Dry run: nothing was written. Apply with --yes; undo later with --undo.');
  if (mode === 'preview') out.push('', 'Nothing was written. Run again with --yes to apply (or --dry-run to only see this).');
  if (mode === 'applied') out.push('', `Recorded in ${JOURNAL}; \`argus-build setup --undo --dir ${plan.app}\` restores the files.`);
  return out.join('\n').replace(/\n{3,}/g, '\n\n');
}

export const journalPath = (appDir: string): string => join(appDir, JOURNAL);

