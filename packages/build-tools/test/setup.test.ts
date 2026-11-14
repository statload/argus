import { createHash } from 'node:crypto';
import { appendFileSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { main } from '../src/cli';
import { clearParseCache } from '../src/setup/ast';
import { expoConfigFacts, functionKeepsPlugins, metroConfigFacts, nextConfigFacts } from '../src/setup/configs';
import { unifiedDiff } from '../src/setup/diff';
import { TOOL_VERSION, discover, forwardsEdgeRequestErrors } from '../src/setup/discover';
import { addExpoPlugin, addPackageScript, addTrpcOnError, prependSideEffectImport, wrapConfigExport } from '../src/setup/edit';
import { suggestFlows } from '../src/setup/flows';
import { applySetup, planSetup, undoSetup } from '../src/setup/setup';
import { classify, satisfies } from '../src/setup/versions';
import { cleanup, tree } from './util';

afterEach(() => {
  cleanup();
  clearParseCache();
});

/** Every file below `dir` with its content (to compare whole trees). */
const snapshot = (dir: string): Record<string, string> => {
  const out: Record<string, string> = {};
  const visit = (d: string, rel: string): void => {
    for (const name of readdirSync(d)) {
      const p = join(d, name);
      if (statSync(p).isDirectory()) visit(p, `${rel}${name}/`);
      else out[`${rel}${name}`] = readFileSync(p, 'utf8');
    }
  };
  visit(dir, '');
  return out;
};

const NEXT_FROM = '@getargus/build-tools/next';
const METRO_FROM = '@getargus/build-tools/metro';
const edited = (r: ReturnType<typeof wrapConfigExport>): string => {
  if (r.kind !== 'edit') throw new Error(`expected an edit, got ${r.kind}: ${'why' in r ? r.why : ''}`);
  return r.content;
};

describe('Next config wrapping (real-world shapes)', () => {
  it('a TS config exporting an identifier', () => {
    const src = "import type { NextConfig } from 'next';\n\nconst nextConfig: NextConfig = { reactStrictMode: true };\n\nexport default nextConfig;\n";
    const out = edited(wrapConfigExport('next.config.ts', src, NEXT_FROM, { allowFunction: true }));
    expect(out).toBe("import type { NextConfig } from 'next';\nimport { withArgus } from '@getargus/build-tools/next';\n\nconst nextConfig: NextConfig = { reactStrictMode: true };\n\nexport default withArgus(nextConfig);\n");
  });

  it('a withX(withY(config)) chain gets withArgus outermost, the chain untouched', () => {
    const src = "const withBundleAnalyzer = require('@next/bundle-analyzer')({ enabled: false });\nconst { withSentryConfig } = require('@sentry/nextjs');\n\nmodule.exports = withSentryConfig(withBundleAnalyzer({ output: 'standalone' }), { silent: true });\n";
    const out = edited(wrapConfigExport('next.config.js', src, NEXT_FROM, { allowFunction: true }));
    expect(out).toContain("const { withArgus } = require('@getargus/build-tools/next');");
    expect(out).toContain("module.exports = withArgus(withSentryConfig(withBundleAnalyzer({ output: 'standalone' }), { silent: true }));");
    expect(out.indexOf("require('@sentry/nextjs')")).toBeLessThan(out.indexOf("require('@getargus/build-tools/next')"));
  });

  it('a function config (phase) => ({…}) and an async one', () => {
    for (const fn of ['(phase) => ({ distDir: phase === "x" ? "a" : "b" })', 'async (phase, { defaultConfig }) => { return { ...defaultConfig }; }']) {
      const out = edited(wrapConfigExport('next.config.mjs', `export default ${fn};\n`, NEXT_FROM, { allowFunction: true }));
      expect(out).toBe(`import { withArgus } from '@getargus/build-tools/next';\n\nexport default withArgus(${fn});\n`);
    }
  });

  it('`satisfies` stays inside the wrapped expression', () => {
    const out = edited(wrapConfigExport('next.config.ts', "import type { NextConfig } from 'next';\nexport default { output: 'standalone' } satisfies NextConfig;\n", NEXT_FROM, { allowFunction: true }));
    expect(out).toContain("export default withArgus({ output: 'standalone' } satisfies NextConfig);");
  });

  it('is idempotent and refuses what it cannot rewrite', () => {
    const wrapped = "import { withArgus } from '@getargus/build-tools/next';\nexport default withArgus({});\n";
    expect(wrapConfigExport('next.config.mjs', wrapped, NEXT_FROM, { allowFunction: true }).kind).toBe('unchanged');
    expect(wrapConfigExport('next.config.mjs', 'export default function config() { return {}; }\n', NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
    expect(wrapConfigExport('next.config.js', 'module.exports = {};\nmodule.exports = { a: 1 };\n', NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
    expect(wrapConfigExport('next.config.js', 'const x = {};\n', NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
    expect(wrapConfigExport('next.config.mjs', 'export default {\n', NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
    // Imported but not applied: a human decision, not something to "fix".
    expect(wrapConfigExport('next.config.mjs', "import { withArgus } from '@getargus/build-tools/next';\nexport default {};\n", NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
    // A local binding of the same name.
    expect(wrapConfigExport('next.config.mjs', 'const withArgus = (c) => c;\nexport default withArgus({});\n', NEXT_FROM, { allowFunction: true }).kind).toBe('refused');
  });

  it('nextConfigFacts reads shape, wrappers and the env block', () => {
    const dir = tree({ 'next.config.ts': "import { withSentryConfig } from '@sentry/nextjs';\nconst config = { output: 'standalone', env: { ARGUS_UPLOAD_KEY: process.env.X } };\nexport default withSentryConfig(config, {});\n" });
    const f = nextConfigFacts(dir);
    expect(f).toMatchObject({ file: 'next.config.ts', shape: 'call', module: 'esm', wrappers: ['withSentryConfig'], argusWrapped: false, output: 'standalone', envKeys: ['ARGUS_UPLOAD_KEY'] });
  });
});

describe('Metro config wrapping', () => {
  it('a config with its own transformer, mutated before export', () => {
    const src = "const { getDefaultConfig } = require('expo/metro-config');\n\nconst config = getDefaultConfig(__dirname);\nconfig.transformer = { ...config.transformer, babelTransformerPath: require.resolve('react-native-svg-transformer') };\nconfig.resolver.sourceExts.push('svg');\n\nmodule.exports = config;\n";
    const out = edited(wrapConfigExport('metro.config.js', src, METRO_FROM, { allowFunction: false }));
    expect(out).toContain("const { getDefaultConfig } = require('expo/metro-config');\nconst { withArgus } = require('@getargus/build-tools/metro');");
    expect(out).toContain('module.exports = withArgus(config);');
    expect(out).toContain("babelTransformerPath: require.resolve('react-native-svg-transformer')");
  });

  it('a plugin chain (NativeWind, Sentry) and an already wrapped config', () => {
    const chain = "const { withNativeWind } = require('nativewind/metro');\nconst { getSentryExpoConfig } = require('@sentry/react-native/metro');\nmodule.exports = withNativeWind(getSentryExpoConfig(__dirname), { input: './global.css' });\n";
    expect(edited(wrapConfigExport('metro.config.js', chain, METRO_FROM, { allowFunction: false }))).toContain("module.exports = withArgus(withNativeWind(getSentryExpoConfig(__dirname), { input: './global.css' }));");
    const dir = tree({ 'metro.config.js': "const { withArgus } = require('@getargus/build-tools/metro');\nmodule.exports = withArgus(require('expo/metro-config').getDefaultConfig(__dirname));\n" });
    expect(metroConfigFacts(dir)).toMatchObject({ argusWrapped: true, shape: 'call' });
  });

  it('refuses a function export (withArgus takes the config object)', () => {
    expect(wrapConfigExport('metro.config.js', 'module.exports = async () => ({});\n', METRO_FROM, { allowFunction: false }).kind).toBe('refused');
    expect(wrapConfigExport('metro.config.js', 'async function build() { return {}; }\nmodule.exports = build;\n', METRO_FROM, { allowFunction: false }).kind).toBe('refused');
  });
});

describe('Expo app config', () => {
  it('app.json + plugins: appends keeping the formatting, never twice', () => {
    const src = '{\n  "expo": {\n    "name": "x",\n    "plugins": [\n      "expo-router",\n      ["expo-build-properties", { "ios": {} }]\n    ]\n  }\n}\n';
    const once = addExpoPlugin(src, '@getargus/expo');
    expect(once.kind).toBe('edit');
    const out = (once as { content: string }).content;
    expect(out).toBe('{\n  "expo": {\n    "name": "x",\n    "plugins": [\n      "expo-router",\n      ["expo-build-properties", { "ios": {} }],\n      "@getargus/expo"\n    ]\n  }\n}\n');
    expect(JSON.parse(out).expo.plugins).toHaveLength(3);
    expect(addExpoPlugin(out, '@getargus/expo').kind).toBe('unchanged');
  });

  it('app.json without plugins gets the key', () => {
    const out = (addExpoPlugin('{\n  "expo": {\n    "name": "x"\n  }\n}\n', '@getargus/expo') as { content: string }).content;
    expect(JSON.parse(out).expo.plugins).toEqual(['@getargus/expo']);
  });

  it('app.config.js exporting a function: keeps app.json plugins only when it spreads config and sets no plugins', () => {
    const keep = tree({ 'app.json': '{"expo":{"plugins":[]}}', 'app.config.js': 'module.exports = ({ config }) => ({ ...config, extra: { a: 1 } });\n' });
    expect(expoConfigFacts(keep)).toMatchObject({ dynamicShape: 'function', dynamicKeepsPlugins: true, plugins: [] });
    const own = tree({ 'app.json': '{"expo":{}}', 'app.config.js': "module.exports = ({ config }) => {\n  if (process.env.X) return { ...config };\n  return { ...config, plugins: ['a'] };\n};\n" });
    expect(expoConfigFacts(own).dynamicKeepsPlugins).toBe(false);
    expect(functionKeepsPlugins({ type: 'Identifier', name: 'x' } as never)).toBeUndefined();
  });

  it('a static app.config object contributes its plugins', () => {
    const dir = tree({ 'app.config.ts': "export default { expo: { name: 'x', plugins: ['expo-router', ['@getargus/expo', { release: 'a@1' }]] } };\n" });
    expect(expoConfigFacts(dir)).toMatchObject({ dynamicShape: 'object', plugins: ['expo-router', '@getargus/expo'], dynamicAddsArgusPlugin: true });
  });
});

describe('small edits', () => {
  it('entry import goes first, after the header comment, and only once', () => {
    const src = "// worker entry\nimport { Worker } from 'bullmq';\n\nnew Worker('q', async () => {});\n";
    const out = (prependSideEffectImport('worker.ts', src, './argus', 'module') as { content: string }).content;
    expect(out).toBe("// worker entry\nimport './argus';\n\nimport { Worker } from 'bullmq';\n\nnew Worker('q', async () => {});\n");
    expect(prependSideEffectImport('worker.ts', out, './argus', 'module').kind).toBe('unchanged');
    expect((prependSideEffectImport('index.js', "'use strict';\nconst x = require('x');\n", './argus', undefined) as { content: string }).content).toBe("'use strict';\nrequire('./argus');\n\nconst x = require('x');\n");
  });

  it('tRPC onError is added, never replaces an existing one', () => {
    const src = "import { fetchRequestHandler } from '@trpc/server/adapters/fetch';\nexport const h = (req) =>\n  fetchRequestHandler({\n    endpoint: '/api/trpc',\n    req,\n  });\n";
    const out = (addTrpcOnError('route.js', src, 3, 'module') as { content: string }).content;
    expect(out).toContain("    req,\n    onError: createTrpcOnError(),\n  });");
    expect(out).toContain("import { createTrpcOnError } from '@getargus/node/trpc';");
    expect(addTrpcOnError('route.js', src.replace('req,', 'req, onError: () => {},'), 3, 'module').kind).toBe('refused');
  });

  it('package scripts are added but never overwritten', () => {
    const src = '{\n  "name": "a",\n  "scripts": {\n    "start": "expo start"\n  }\n}\n';
    const out = (addPackageScript(src, 'argus:upload', 'argus-build upload expo-export --dir dist') as { content: string }).content;
    expect(JSON.parse(out).scripts).toEqual({ start: 'expo start', 'argus:upload': 'argus-build upload expo-export --dir dist' });
    expect(addPackageScript(out, 'argus:upload', 'other').kind).toBe('refused');
  });

  it('unified diff shows removals before additions', () => {
    expect(unifiedDiff('f', 'a\nb\nc\n', 'a\nB\nc\n')).toBe('--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n a\n-b\n+B\n c\n ');
  });
});

describe('discovery', () => {
  const monorepo = (): string =>
    tree({
      'package.json': JSON.stringify({ name: 'root', private: true, packageManager: 'pnpm@9.12.0' }),
      'pnpm-workspace.yaml': 'packages:\n  - "apps/*"\n  - "packages/*"\n',
      'pnpm-lock.yaml': 'lockfileVersion: "9.0"\nimporters:\n  apps/worker:\n    dependencies:\n      bullmq:\n        specifier: ^5.0.0\n        version: 5.76.9\n',
      // A connected worker service with a one-off script that is not connected.
      'apps/worker/package.json': JSON.stringify({ name: 'worker', type: 'module', scripts: { start: 'tsx src/index.ts', 'ops:fix': 'tsx src/fix-cli.ts', test: 'vitest' }, dependencies: { '@getargus/node': '0.5.0', bullmq: '^5.0.0' } }),
      'apps/worker/tsconfig.json': '{}',
      'apps/worker/src/index.ts': "import './instrument';\nimport { createWorker } from './lib/create-worker';\nimport { mailQueue } from '@acme/jobs';\ncreateWorker(mailQueue, async () => {});\ncreateWorker('billing', async () => {});\n",
      'apps/worker/src/instrument.ts': "import * as Argus from '@getargus/node/compat';\nif (process.env.ARGUS_DSN) Argus.init({ dsn: process.env.ARGUS_DSN, release: process.env.GIT_SHA });\n",
      'apps/worker/src/lib/create-worker.ts': "import { Worker } from 'bullmq';\nexport function createWorker(name: string, processor: any) {\n  return new Worker(name, processor, {});\n}\n",
      'apps/worker/src/fix-cli.ts': "import { Queue } from 'bullmq';\nconst q = new Queue('billing');\nawait q.upsertJobScheduler('nightly', { pattern: '0 3 * * *' });\n",
      'apps/worker/test/x.test.ts': "import { init } from '@getargus/node';\ninit({ dsn: 'https://k@h' });\n",
      'packages/jobs/package.json': JSON.stringify({ name: '@acme/jobs', exports: { '.': './src/index.ts' } }),
      'packages/jobs/src/index.ts': "export const mailQueue = 'mail';\n",
      // An Expo app whose init is inside a function the root layout calls.
      'apps/mobile/package.json': JSON.stringify({ name: 'mobile', main: 'expo-router/entry', scripts: { start: 'expo start' }, dependencies: { expo: '~57.0.0', 'expo-router': '~57.0.0', 'react-native': '0.86.3', '@getargus/react-native': '0.5.0', '@getargus/expo': '0.5.0' } }),
      'apps/mobile/app.json': JSON.stringify({ expo: { plugins: ['expo-router', '@getargus/expo'] } }),
      'apps/mobile/app/_layout.tsx': "import { startObservability } from '../src/obs';\nstartObservability();\nexport default function Layout() { return null; }\n",
      'apps/mobile/src/obs.ts': "import { init } from '@getargus/react-native';\nfunction initArgus() { init({ dsn: process.env.EXPO_PUBLIC_ARGUS_DSN }); }\nexport function startObservability() { initArgus(); }\n",
      // A Next app with nothing connected, and its tRPC router in a workspace package.
      'apps/web/package.json': JSON.stringify({ name: 'web', scripts: { build: 'next build', dev: 'next dev' }, dependencies: { next: '15.5.29', '@trpc/server': '11.28.0', '@acme/api': '*' } }),
      'apps/web/app/layout.tsx': 'export default function L({ children }) { return <html><body>{children}</body></html>; }\n',
      'apps/web/app/api/trpc/[trpc]/route.ts': "import { handle } from '@acme/api/handler';\nexport { handle as GET };\n",
      'apps/web/instrumentation.ts': "import * as Sentry from '@sentry/nextjs';\nexport async function register() { Sentry.init({}); }\n",
      'packages/api/package.json': JSON.stringify({ name: '@acme/api', exports: { './handler': './src/handler.ts' } }),
      'packages/api/src/trpc.ts': "import { initTRPC } from '@trpc/server';\nconst t = initTRPC.context<{}>().create();\nexport const router = t.router;\nexport const procedure = t.procedure;\n",
      'packages/api/src/offers.ts': "import { router, procedure } from './trpc';\nconst extra = { cancel: procedure.mutation(() => 1) };\nexport const offersRouter = router({ create: procedure.input(null as never).mutation(() => 1), list: procedure.query(() => []), ...extra });\n",
      'packages/api/src/root.ts': "import { router } from './trpc';\nimport { offersRouter } from './offers';\nexport const appRouter = router({ offers: offersRouter, admin: router({ createUser: procedure.mutation(() => 1) }) });\nimport { procedure } from './trpc';\n",
      'packages/api/src/handler.ts': "import { fetchRequestHandler } from '@trpc/server/adapters/fetch';\nimport { appRouter } from './root';\nexport const handle = (req: Request) => fetchRequestHandler({ endpoint: '/api/trpc', req, router: appRouter, onError: () => {} });\n",
    });

  it('instrumentBullmq(bullmq) once at startup: every worker reports, factories included; no BullMQ gap', () => {
    const dir = monorepo();
    writeFileSync(join(dir, 'apps/worker/src/instrument.ts'), "import * as Argus from '@getargus/node/compat';\nimport * as bullmq from 'bullmq';\nimport { instrumentBullmq } from '@getargus/node/bullmq';\nif (process.env.ARGUS_DSN) Argus.init({ dsn: process.env.ARGUS_DSN, release: process.env.GIT_SHA });\ninstrumentBullmq(bullmq);\n");
    const worker = discover({ dir }).apps.find((a) => a.path === 'apps/worker')!;
    expect(worker.bullmq!.processWide).toMatchObject({ file: expect.stringMatching(/apps\/worker\/src\/instrument\.ts$/), line: 5 });
    expect(worker.bullmq!.workers.map((w) => [w.name, w.instrumentWorker, w.wrapProcessor])).toEqual([['mail', true, true], ['billing', true, true]]);
    expect(worker.bullmq!.factories.every((f) => f.instrumented)).toBe(true);
    expect(worker.gaps.map((g) => g.id)).not.toContain('bullmq');
  });

  it('counts connected and unconnected entry points without false "connected"', () => {
    const r = discover({ dir: monorepo() });
    const app = (p: string) => r.apps.find((a) => a.path === p)!;
    expect(r.apps.map((a) => a.path).sort()).toEqual(['apps/mobile', 'apps/web', 'apps/worker']);
    expect(r.libraries.sort()).toEqual(['packages/api', 'packages/jobs']);

    const worker = app('apps/worker');
    const eps = Object.fromEntries(worker.entryPoints.map((e) => [e.id, [e.connected, e.role]]));
    expect(eps).toEqual({ 'process:apps/worker/src/index.ts': ['yes', 'service'], 'process:apps/worker/src/fix-cli.ts': ['no', 'script'] });
    expect(worker.entryPoints[0]!.order).toBe('first');
    expect(worker.entryPoints[0]!.reason).toContain('only under a condition');
    // Test files are not the app: one init, not two.
    expect(worker.argus.initCount).toBe(1);
    expect(worker.argus.initSites[0]).toMatchObject({ file: 'apps/worker/src/instrument.ts', placement: 'conditional', release: 'env GIT_SHA' });
    // Workers built by a factory, names followed through a workspace package; none reports to Argus.
    expect(worker.bullmq!.workers.map((w) => [w.name, w.via, w.instrumentWorker])).toEqual([['mail', 'createWorker', false], ['billing', 'createWorker', false]]);
    expect(worker.bullmq!.schedulers).toMatchObject([{ kind: 'upsertJobScheduler', id: 'nightly' }]);
    expect(worker.versions.find((v) => v.package === 'bullmq')).toMatchObject({ installed: '5.76.9', source: 'pnpm-lock.yaml', support: { class: 'supported', row: 'BullMQ 5.76.9' } });
    expect(worker.gaps.map((g) => g.id)).toContain('bullmq');

    const mobile = app('apps/mobile');
    expect(Object.fromEntries(mobile.entryPoints.map((e) => [e.id, e.connected]))).toEqual({ 'expo:js': 'yes', 'expo:native': 'yes' });
    expect(mobile.argus.initSites[0]!.placement).toContain('startObservability() at apps/mobile/app/_layout.tsx:2');
    expect(mobile.argus.artifactUpload.state).toBe('missing');
    expect(mobile.argus.dsn.mode).toBe('build-time');

    const web = app('apps/web');
    expect(web.entryPoints.every((e) => e.connected === 'no')).toBe(true);
    expect(web.trpc!.procedures.map((p) => `${p.path}:${p.type}`)).toEqual(['admin.createUser:mutation', 'offers.cancel:mutation', 'offers.create:mutation', 'offers.list:query']);
    expect(web.trpc!.adapters[0]).toMatchObject({ file: 'packages/api/src/handler.ts', onError: 'other' });
    // Guesses only, from mutations, admin routers left out.
    expect(web.flowSuggestions.map((f) => f.procedure)).toEqual(['offers.create', 'offers.cancel']);
    expect(web.flowSuggestions.every((f) => f.guess)).toBe(true);
  });

  it('setup never writes outside the app: an adapter in a workspace package becomes a manual step', () => {
    const root = monorepo();
    const before = snapshot(root);
    const plan = planSetup({ dir: join(root, 'apps/web'), install: false });
    expect(plan.manual.some((m) => m.file === 'packages/api/src/handler.ts' && /outside this app/.test(m.why))).toBe(true);
    // The existing (Sentry) instrumentation.ts is not rewritten.
    expect(plan.manual.some((m) => m.file === 'instrumentation.ts')).toBe(true);
    applySetup(plan, { install: false });
    const after = snapshot(root);
    for (const [path, content] of Object.entries(before)) if (!path.startsWith('apps/web/')) expect(after[path], path).toBe(content);
    expect(Object.keys(after).filter((p) => !(p in before)).every((p) => p.startsWith('apps/web/'))).toBe(true);
  });
});

describe('setup: apply, second run, undo', () => {
  const app = (): string =>
    tree({
      'package.json': '{\n  "name": "shop",\n  "type": "module",\n  "scripts": {\n    "build": "next build",\n    "worker": "node worker/index.ts"\n  },\n  "dependencies": {\n    "next": "15.5.29"\n  }\n}\n',
      'package-lock.json': '{}\n',
      'tsconfig.json': '{}',
      'next.config.ts': "const config = {};\nexport default config;\n",
      'app/layout.tsx': 'export default function L({ children }: { children: React.ReactNode }) {\n  return (\n    <html>\n      <body>{children}</body>\n    </html>\n  );\n}\n',
      'app/api/trpc/[trpc]/route.ts': "import { fetchRequestHandler } from '@trpc/server/adapters/fetch';\nimport { initTRPC } from '@trpc/server';\nconst t = initTRPC.create();\nconst appRouter = t.router({ a: t.procedure.query(() => 1) });\nconst handler = (req: Request) => fetchRequestHandler({ endpoint: '/api/trpc', req, router: appRouter });\nexport { handler as GET };\n",
      'worker/index.ts': "import { Worker } from 'bullmq';\nconst w = new Worker('q', async () => {}, {});\n",
      '.gitignore': 'node_modules\n',
    });

  it('writes, records, changes nothing the second time, and undo restores every byte', () => {
    const dir = app();
    const before = snapshot(dir);
    const calls: string[][] = [];
    const exec = (argv: string[]): number => {
      calls.push(argv);
      return 0;
    };
    const plan = planSetup({ dir, withVerifyRoute: true });
    expect(plan.install!.commands).toEqual([['npm', 'install', `@getargus/node@^${TOOL_VERSION}`, `@getargus/browser@^${TOOL_VERSION}`, `@getargus/build-tools@^${TOOL_VERSION}`]]);
    expect(plan.changes.map((c) => c.path).sort()).toEqual(
      ['.env.example', '.gitignore', 'app/api/argus-verify/route.ts', 'app/api/trpc/[trpc]/route.ts', 'app/argus-verify/page.tsx', 'app/argus-verify/verify-client.tsx', 'app/layout.tsx', 'instrumentation-client.ts', 'instrumentation.ts', 'next.config.ts', 'worker/argus.ts', 'worker/index.ts'].sort(),
    );
    applySetup(plan, { exec });
    expect(calls).toHaveLength(1);
    expect(readFileSync(join(dir, 'worker/index.ts'), 'utf8')).toBe("import './argus';\n\nimport { Worker } from 'bullmq';\nimport { instrumentWorker, wrapProcessor } from '@getargus/node/bullmq';\nconst w = new Worker('q', wrapProcessor(async () => {}), {});\ninstrumentWorker(w);\n");

    // The fake install did not add the packages: say they are there, as a real install would.
    const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
    pkg.dependencies = { ...pkg.dependencies, '@getargus/node': `^${TOOL_VERSION}`, '@getargus/browser': `^${TOOL_VERSION}`, '@getargus/build-tools': `^${TOOL_VERSION}` };
    const pkgText = `${JSON.stringify(pkg, null, 2)}\n`;
    writeFileSync(join(dir, 'package.json'), pkgText);
    // …which the journal must accept as the install's own change.
    const journalPath = join(dir, '.argus/setup/journal.json');
    const journal = JSON.parse(readFileSync(journalPath, 'utf8'));
    const entry = journal.runs[0].files.find((f: { path: string }) => f.path.endsWith('package.json'));
    entry.afterSha256 = createHash('sha256').update(pkgText).digest('hex');
    writeFileSync(journalPath, JSON.stringify(journal));

    clearParseCache();
    const again = planSetup({ dir, withVerifyRoute: true });
    expect(again.changes).toEqual([]);
    expect(again.install).toBeUndefined();

    const undone = undoSetup(dir);
    expect(undone.skipped).toEqual([]);
    expect(snapshot(dir)).toEqual(before);
  });

  it('undo leaves a file alone that was edited after setup', () => {
    const dir = app();
    applySetup(planSetup({ dir, install: false }), { install: false });
    appendFileSync(join(dir, 'next.config.ts'), '// mine\n');
    const u = undoSetup(dir);
    expect(u.skipped.map((s) => s.path)).toEqual([join(dir, 'next.config.ts')]);
    expect(readFileSync(join(dir, 'next.config.ts'), 'utf8')).toContain('// mine');
  });

  it('the CLI: --dry-run writes nothing and shows a diff', async () => {
    const dir = app();
    const before = snapshot(dir);
    const out: string[] = [];
    const code = await main(['setup', '--dry-run'], { cwd: dir, env: {}, out: (t) => out.push(t), err: (t) => out.push(t) });
    expect(code).toBe(0);
    expect(out.join('\n')).toContain('+export default withArgus(config);');
    expect(out.join('\n')).toContain('Dry run: nothing was written.');
    expect(snapshot(dir)).toEqual(before);
  });
});

describe('Next: Edge runtime and CSP (G8)', () => {
  const edgeApp = (instrumentation?: string, extra: Record<string, string> = {}) =>
    tree({
      'package.json': '{\n  "name": "edge-shop",\n  "type": "module",\n  "scripts": { "build": "next build" },\n  "dependencies": { "next": "15.5.29", "@getargus/node": "^0.5.0", "@getargus/browser": "^0.5.0", "@getargus/build-tools": "^0.5.0" }\n}\n',
      'package-lock.json': '{}\n',
      'tsconfig.json': '{}',
      'next.config.mjs': "import { withArgus } from '@getargus/build-tools/next';\nexport default withArgus({});\n",
      'app/layout.tsx': 'export default function L({ children }: { children: React.ReactNode }) {\n  return (\n    <html>\n      <body>{children}</body>\n    </html>\n  );\n}\n',
      'app/geo/page.tsx': "export const runtime = 'edge';\nexport default function P() { return null; }\n",
      'instrumentation-client.ts': "import { initClient } from '@getargus/browser/next';\ninitClient();\n",
      ...(instrumentation ? { 'instrumentation.ts': instrumentation } : {}),
      ...extra,
    });
  const gaps = (dir: string) => discover({ dir }).apps[0]!.gaps.map((g) => `${g.id}:${g.severity}`);

  it('the instrumentation setup writes hands request errors of both runtimes to Argus', () => {
    const dir = edgeApp();
    applySetup(planSetup({ dir, install: false }), { install: false });
    const written = readFileSync(join(dir, 'instrumentation.ts'), 'utf8');
    expect(written).toMatch(/NEXT_RUNTIME === 'edge'[\s\S]*onRequestError[\s\S]*@getargus\/node\/next-edge/);
    expect(forwardsEdgeRequestErrors(written)).toBe(true);
    clearParseCache();
    expect(gaps(dir).filter((g) => g.startsWith('entry:'))).toEqual([]);
  });

  it('an onRequestError that only forwards on Node is a gap when the app has Edge code', () => {
    const nodeOnly = [
      'export async function register() {',
      "  if (process.env.NEXT_RUNTIME === 'nodejs') { const { register } = await import('@getargus/node/next'); register(); }",
      "  else if (process.env.NEXT_RUNTIME === 'edge') { const { register } = await import('@getargus/node/next-edge'); register({ dsn: process.env.ARGUS_DSN }); }",
      '}',
      'export const onRequestError = async (...args: unknown[]) => {',
      "  if (process.env.NEXT_RUNTIME === 'nodejs') { const { onRequestError } = await import('@getargus/node/next'); return (onRequestError as (...a: unknown[]) => Promise<void>)(...args); }",
      '};',
      '',
    ].join('\n');
    expect(forwardsEdgeRequestErrors(nodeOnly)).toBe(false);
    expect(gaps(edgeApp(nodeOnly))).toContain('entry:next:edge-errors:high');
  });

  it('a CSP the app sets is named in the setup notes', () => {
    const dir = edgeApp(undefined, {
      'middleware.ts': "export function middleware() { const h = new Headers(); h.set('Content-Security-Policy', \"connect-src 'self'\"); return new Response(null, { headers: h }); }\n",
    });
    const plan = planSetup({ dir, install: false });
    expect(plan.notes.join('\n')).toMatch(/middleware\.ts sets a Content-Security-Policy: add the Argus origin to connect-src/);
    clearParseCache();
    expect(planSetup({ dir: edgeApp(), install: false }).notes.join('\n')).not.toMatch(/Content-Security-Policy/);
  });
});

describe('support matrix and flows', () => {
  it('classifies with the same rows docs/VERIFICATION.md shows', () => {
    expect(satisfies([15, 5, 29], '15.5.29')).toBe(true);
    expect(satisfies([57, 2, 0], '<57.0.0 || >=58.0.0')).toBe(false);
    expect(classify('next', '15.5.29', { appKind: 'next', facts: { router: 'app', bundler: 'webpack' } })).toMatchObject({ class: 'supported' });
    // Same version, a fact not known: never "supported".
    expect(classify('next', '15.5.29', { appKind: 'next', facts: {} })?.class).toBe('expected-unverified');
    expect(classify('next', '15.3.0', { appKind: 'next', facts: {} })).toMatchObject({ row: 'Next.js below 15.4', status: 'Limited' });
    expect(classify('expo', '56.0.1', { appKind: 'expo', facts: {} })?.class).toBe('unsupported');
    expect(classify('react-native', '0.86.5', { appKind: 'expo', facts: {} })).toMatchObject({ class: 'expected-unverified', row: 'React Native 0.86.x, other patch' });
    expect(classify('react-native', '0.85.0', { appKind: 'expo', facts: {} })?.class).toBe('unsupported');
    expect(classify('next', undefined, { appKind: 'next', facts: {} })?.status).toBe('could not determine the installed version');
  });

  it('flow suggestions are guesses from mutations only', () => {
    const s = suggestFlows([
      { path: 'offers.create', type: 'mutation', file: 'a', line: 1 },
      { path: 'offers.list', type: 'query', file: 'a', line: 2 },
      { path: 'admin.users.create', type: 'mutation', file: 'a', line: 3 },
      { path: 'profile.updateAvatar', type: 'mutation', file: 'a', line: 4 },
    ]);
    expect(s.map((x) => x.procedure)).toEqual(['offers.create']);
    expect(s[0]).toMatchObject({ guess: true, reason: expect.stringContaining('create') });
  });
});
