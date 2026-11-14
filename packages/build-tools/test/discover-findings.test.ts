/**
 * Discovery findings of the first real integration (a Next + tRPC + BullMQ monorepo): Edge code
 * that is not Edge, an onError that composes Argus' handler, a worker image that runs its sources.
 */
import { utimesSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { clearParseCache } from '../src/setup/ast';
import { finalStageCommand } from '../src/setup/commands';
import { discover, type AppReport } from '../src/setup/discover';
import { staticChecks } from '../src/setup/doctor';
import { planSetup } from '../src/setup/setup';
import { cleanup, tree } from './util';

afterEach(() => {
  cleanup();
  clearParseCache();
});

const NODE_ONLY_INSTRUMENTATION = "export async function register() {\n  if (process.env.NEXT_RUNTIME !== 'nodejs') return;\n  const { register } = await import('@getargus/node/next');\n  register();\n}\n";

const nextApp = (files: Record<string, string>): string =>
  tree({
    'package.json': JSON.stringify({ name: 'web', scripts: { build: 'next build', start: 'next start' }, dependencies: { next: '15.5.29', '@getargus/node': '0.6.0', '@getargus/browser': '0.6.0', '@getargus/build-tools': '0.6.0' } }),
    'next.config.ts': "import { withArgus } from '@getargus/build-tools/next';\nexport default withArgus({});\n",
    'src/app/layout.tsx': 'export default function L({ children }) { return children; }\n',
    'src/instrumentation.ts': NODE_ONLY_INSTRUMENTATION,
    'src/instrumentation-client.ts': "import { initClient } from '@getargus/browser/next';\ninitClient();\n",
    ...files,
  });

const app = (dir: string): AppReport => discover({ dir }).apps[0]!;
const edge = (dir: string) => app(dir).entryPoints.find((e) => e.id === 'next:edge');
const MIDDLEWARE_BODY = "import { NextResponse } from 'next/server';\nexport function middleware() { return NextResponse.next(); }\n";
const EMPTY_MANIFEST = JSON.stringify({ version: 3, middleware: {}, functions: {}, sortedMiddleware: [] });
// Parsing and discovery only, nothing waits; the long timeout is for a heavily loaded machine.

describe('Next Edge code', { timeout: 60_000 }, () => {
  it("a middleware that declares config.runtime: 'nodejs' is not Edge code; doctor has no Edge failure", () => {
    const dir = nextApp({ 'src/middleware.ts': `${MIDDLEWARE_BODY}export const config = {\n  matcher: ['/((?!_next/static).*)'],\n  runtime: "nodejs",\n};\n` });
    expect(edge(dir)).toBeUndefined();
    expect(app(dir).gaps.map((g) => g.id)).not.toContain('entry:next:edge');
    expect(staticChecks(dir).filter((c) => c.status === 'fail')).toEqual([]);
  });

  it('`const config = {…} satisfies MiddlewareConfig; export { config }` is read the same way', () => {
    const dir = nextApp({ 'src/middleware.ts': `${MIDDLEWARE_BODY}const config = { runtime: 'nodejs' } satisfies Record<string, unknown>;\nexport { config };\n` });
    expect(edge(dir)).toBeUndefined();
  });

  it('a build whose middleware-manifest has no Edge entries settles a middleware that declares nothing', () => {
    const dir = nextApp({ 'src/middleware.ts': MIDDLEWARE_BODY, '.next/server/middleware-manifest.json': EMPTY_MANIFEST });
    const t = Date.now() / 1000;
    utimesSync(join(dir, 'src/middleware.ts'), t - 60, t - 60);
    utimesSync(join(dir, '.next/server/middleware-manifest.json'), t, t);
    expect(edge(dir)).toBeUndefined();
  });

  it('a build older than the middleware does not settle it (stale build): still Edge', () => {
    const dir = nextApp({ 'src/middleware.ts': MIDDLEWARE_BODY, '.next/server/middleware-manifest.json': EMPTY_MANIFEST });
    const t = Date.now() / 1000;
    utimesSync(join(dir, '.next/server/middleware-manifest.json'), t - 60, t - 60);
    utimesSync(join(dir, 'src/middleware.ts'), t, t);
    expect(edge(dir)).toMatchObject({ connected: 'no', via: ['src/middleware.ts (middleware runs on Edge)'] });
  });

  it('a real Edge middleware is still reported: no declaration, runtime: "edge", or Edge entries in the build', () => {
    const none = nextApp({ 'src/middleware.ts': MIDDLEWARE_BODY });
    expect(edge(none)).toMatchObject({ connected: 'no', via: ['src/middleware.ts (middleware runs on Edge)'] });
    expect(app(none).gaps.find((g) => g.id === 'entry:next:edge')?.severity).toBe('high');
    expect(staticChecks(none).some((c) => c.id.endsWith(':entry:next:edge') && c.status === 'fail')).toBe(true);

    const declared = nextApp({ 'src/middleware.ts': `${MIDDLEWARE_BODY}export const config = { runtime: 'edge' };\n`, '.next/server/middleware-manifest.json': EMPTY_MANIFEST });
    expect(edge(declared)?.via).toEqual(["src/middleware.ts (middleware, runtime: 'edge')"]);

    const computed = nextApp({ 'src/middleware.ts': `${MIDDLEWARE_BODY}const rt = process.env.RT;\nexport const config = { runtime: rt };\n` });
    expect(edge(computed)?.via).toEqual(['src/middleware.ts (middleware runs on Edge; its config.runtime is not a literal)']);

    const built = nextApp({ '.next/server/middleware-manifest.json': JSON.stringify({ version: 3, middleware: { '/': { name: 'middleware' } }, functions: { '/api/ping/route': { name: 'app/api/ping/route' } } }) });
    expect(edge(built)?.via).toEqual(['.next/server/middleware-manifest.json (the last build has Edge code: middleware /, /api/ping/route)']);
  });

  it('an Edge middleware connected through register() of @getargus/node/next-edge is connected', () => {
    const dir = nextApp({
      'src/middleware.ts': MIDDLEWARE_BODY,
      'src/instrumentation.ts': "export async function register() {\n  if (process.env.NEXT_RUNTIME === 'edge') {\n    const { register } = await import('@getargus/node/next-edge');\n    register();\n  }\n}\n",
    });
    expect(edge(dir)?.connected).toBe('yes');
  });

  it("route segments: runtime = 'edge' is Edge code, runtime = 'nodejs' is not", () => {
    const dir = nextApp({
      'src/app/api/a/route.ts': "export const runtime = 'edge';\nexport function GET() { return new Response('a'); }\n",
      'src/app/api/b/route.ts': "export const runtime = 'nodejs';\nexport function GET() { return new Response('b'); }\n",
    });
    expect(edge(dir)?.via).toEqual(["src/app/api/a/route.ts (runtime = 'edge')"]);
    const node = nextApp({ 'src/app/api/b/route.ts': "export const runtime = 'nodejs';\nexport function GET() { return new Response('b'); }\n" });
    expect(edge(node)).toBeUndefined();
  });
});

describe('tRPC onError that composes createTrpcOnError', { timeout: 60_000 }, () => {
  const handler = (onError: string, extra = ''): string =>
    nextApp({
      'package.json': JSON.stringify({ name: 'web', scripts: { build: 'next build' }, dependencies: { next: '15.5.29', '@trpc/server': '11.28.0', '@getargus/node': '0.6.0' } }),
      'src/server/trpc.ts': "import { initTRPC } from '@trpc/server';\nconst t = initTRPC.create();\nexport const appRouter = t.router({ ping: t.procedure.query(() => 1) });\n",
      'src/app/api/trpc/[trpc]/route.ts': `import { fetchRequestHandler } from '@trpc/server/adapters/fetch';\nimport { createTrpcOnError } from '@getargus/node/trpc';\nimport { appRouter } from '../../../../server/trpc';\nconst log = (x: unknown) => console.log(x);\n${extra}export const GET = (req: Request) =>\n  fetchRequestHandler({\n    endpoint: '/api/trpc',\n    req,\n    router: appRouter,\n    ${onError}\n  });\n`,
    });
  const onError = (dir: string) => app(dir).trpc!.adapters[0]!.onError;
  const ARGUS = 'const argusOnError = createTrpcOnError({});\n';

  it('an arrow that calls the SDK handler with its argument, then does its own work, is connected', () => {
    const dir = handler('onError: (opts) => {\n      argusOnError(opts);\n      const { error, path } = opts;\n      log({ error, path });\n    },', ARGUS);
    expect(onError(dir)).toBe('argus');
    expect(app(dir).gaps.map((g) => g.id)).not.toContain('trpc');
  });

  it('createTrpcOnError(x)(opts) inline, an expression body, a method and a named function are connected', () => {
    expect(onError(handler('onError: (opts) => { createTrpcOnError()(opts); log(opts); },'))).toBe('argus');
    expect(onError(handler('onError: (o) => argusOnError(o),', ARGUS))).toBe('argus');
    expect(onError(handler('onError(info) {\n      log(info);\n      argusOnError(info);\n    },', ARGUS))).toBe('argus');
    expect(onError(handler('onError: report,', `${ARGUS}function report(info: unknown) { argusOnError(info); }\n`))).toBe('argus');
    // The direct forms stay as they were.
    expect(onError(handler('onError: createTrpcOnError(),'))).toBe('argus');
    expect(onError(handler('onError: argusOnError,', ARGUS))).toBe('argus');
  });

  it('a callback that does not pass its argument to the SDK handler stays "other"', () => {
    for (const body of [
      'onError: (opts) => { log(opts); },',
      'onError: (opts) => { argusOnError; log(opts); },',
      'onError: ({ error }) => { argusOnError(error); },',
      'onError: (opts) => { log(opts); other(opts); },',
    ]) {
      const dir = handler(body, `${ARGUS}const other = (x: unknown) => x;\n`);
      expect(onError(dir), body).toBe('other');
      expect(app(dir).gaps.map((g) => g.id), body).toContain('trpc');
    }
  });
});

describe('a Node service: what production runs decides whether artifacts are needed', { timeout: 60_000 }, () => {
  // The shape of a worker image that runs its TypeScript sources with tsx (no build output).
  const MULTI_STAGE = [
    'FROM node:20-alpine AS base',
    'WORKDIR /repo',
    'FROM base AS deps',
    'COPY . .',
    'RUN pnpm install --frozen-lockfile',
    'FROM deps AS deploy',
    'RUN pnpm deploy --filter worker --prod /deploy',
    '# a recipe image, not the service',
    'FROM deps AS tools',
    'CMD ["true"]',
    'FROM base AS runner',
    'ENV NODE_ENV=production',
    'COPY --from=deploy /deploy ./',
    'USER node',
    'CMD ["node_modules/.bin/tsx", "src/index.ts"]',
    '',
  ].join('\n');
  const worker = (files: Record<string, string>, scripts: Record<string, string> = { dev: 'tsx watch src/index.ts', build: 'tsc -p tsconfig.json', start: 'node dist/index.js' }): string =>
    tree({
      'package.json': JSON.stringify({ name: 'worker', type: 'module', scripts, dependencies: { '@getargus/node': '0.6.0', tsx: '^4.19.0' } }),
      'tsconfig.json': JSON.stringify({ compilerOptions: { outDir: 'dist', rootDir: 'src' } }),
      'src/index.ts': "import './instrument';\nconsole.log('up');\n",
      'src/instrument.ts': "import { init } from '@getargus/node';\ninit({ release: process.env.GIT_SHA });\n",
      ...files,
    });
  const upload = (dir: string) => app(dir).argus.artifactUpload;

  it('the final stage runs the sources with tsx: no build step, no artifact needed (scripts.start is node dist/…)', () => {
    const au = upload(worker({ Dockerfile: MULTI_STAGE }));
    expect(au.state).toBe('not-needed');
    expect(au.detail).toBe('no build step: source is run directly (Dockerfile:15 CMD (final stage): tsx src/index.ts), no artifact needed');
    // No upload step: the evidence list (upload commands) stays empty.
    expect(au.evidence).toEqual([]);
  });

  it('the final stage runs compiled output without source maps: missing; with --enable-source-maps / NODE_OPTIONS: not needed', () => {
    const compiled = MULTI_STAGE.replace('CMD ["node_modules/.bin/tsx", "src/index.ts"]', 'CMD ["node", "dist/index.js"]');
    expect(upload(worker({ Dockerfile: compiled }))).toMatchObject({ state: 'missing', detail: expect.stringContaining('Dockerfile:15 CMD (final stage) runs compiled output (node dist/index.js)') });
    expect(app(worker({ Dockerfile: compiled })).gaps.map((g) => g.id)).toContain('artifacts');
    expect(upload(worker({ Dockerfile: compiled.replace('"node", "dist', '"node", "--enable-source-maps", "dist') })).state).toBe('not-needed');
    expect(upload(worker({ Dockerfile: compiled.replace('ENV NODE_ENV=production', 'ENV NODE_ENV=production NODE_OPTIONS=--enable-source-maps') })).state).toBe('not-needed');
  });

  it('a package-manager CMD is followed into the script; a CMD inherited from the stage it is built FROM counts', () => {
    const viaScript = upload(worker({ Dockerfile: 'FROM node:20\nCOPY . .\nCMD ["pnpm", "run", "serve"]\n' }, { serve: 'tsx src/index.ts', start: 'node dist/index.js' }));
    expect(viaScript).toMatchObject({ state: 'not-needed', detail: 'no build step: source is run directly (Dockerfile:3 CMD (final stage) → scripts.serve: tsx src/index.ts), no artifact needed' });
    const inherited = upload(worker({ Dockerfile: 'FROM node:20 AS base\nCMD ["tsx", "src/index.ts"]\nFROM base AS runner\nCOPY . .\n' }));
    expect(inherited.state).toBe('not-needed');
  });

  it('without a production Dockerfile, a compiled start next to a tsx dev script stays undetermined (dev is not production)', () => {
    for (const files of [{}, { 'Dockerfile.dev': 'FROM node:20\nCMD ["tsx", "watch", "src/index.ts"]\n' }] as Record<string, string>[]) {
      const au = upload(worker(files));
      expect(au.state).toBe('undetermined');
      expect(au.detail).toContain('scripts.dev is never taken as production');
    }
  });

  it('finalStageCommand: last stage, ENTRYPOINT + CMD, ENV of the chain, comments and continuations', () => {
    expect(finalStageCommand('FROM a AS one\nENV A=1\nCMD ["x"]\nFROM one AS two\nENV B 2\nENTRYPOINT ["node"]\n# CMD ["nope"]\nCMD ["--enable-source-maps", \\\n  "dist/index.js"]\n')).toEqual({ instruction: 'ENTRYPOINT + CMD', command: 'node --enable-source-maps dist/index.js', line: 6, env: { A: '1', B: '2' } });
    expect(finalStageCommand('FROM a\nCMD ["x"]\nFROM b\nRUN y\n')).toBeUndefined();
  });
});

describe('Next: data clients are instrumented where they are created', { timeout: 60_000 }, () => {
  const clients = (instrumentation: string): string =>
    nextApp({
      'src/server/db.ts': "import postgres from 'postgres';\nimport { instrumentPostgres } from '@getargus/node/postgres';\nexport const sql = instrumentPostgres(postgres(process.env.DATABASE_URL!));\n",
      'src/server/redis.ts': "import Redis from 'ioredis';\nexport const redis = new Redis(process.env.REDIS_URL!);\n",
      'src/app/api/x/route.ts': "import { sql } from '../../../server/db';\nimport { redis } from '../../../server/redis';\nexport async function GET() { await redis.get('k'); return Response.json(await sql`select 1`); }\n",
      'src/instrumentation.ts': instrumentation,
    });
  const CLASS_STATIC = "import Redis from 'ioredis';\nimport { instrumentRedis } from '@getargus/node/redis';\nexport async function register() {\n  if (process.env.NEXT_RUNTIME !== 'nodejs') return;\n  const { register } = await import('@getargus/node/next');\n  register();\n  instrumentRedis(Redis);\n}\n";
  const CLASS_DYNAMIC = "export async function register() {\n  if (process.env.NEXT_RUNTIME !== 'nodejs') return;\n  const { register } = await import('@getargus/node/next');\n  register();\n  const { instrumentRedis } = await import('@getargus/node/redis');\n  const { default: Redis } = await import('ioredis');\n  instrumentRedis(Redis);\n}\n";

  it('a class-level instrumentRedis(Redis) in instrumentation.ts is a warning with the instance-level fix, never a failure', () => {
    for (const src of [CLASS_STATIC, CLASS_DYNAMIC]) {
      const dir = clients(src);
      const next = app(dir).build.next!;
      expect(next.dataClients).toEqual({ modules: ['ioredis', 'postgres'], patchedInInstrumentation: [{ file: 'src/instrumentation.ts', line: 7, call: 'instrumentRedis(Redis)' }] });
      const gap = app(dir).gaps.find((g) => g.id.startsWith('instrument-at-creation:'))!;
      expect(gap).toMatchObject({ severity: 'medium', fix: expect.stringContaining('instrumentRedis(new Redis(url))') });
      const checks = staticChecks(dir);
      expect(checks.find((c) => c.id.includes('instrument-at-creation'))?.status).toBe('warn');
      expect(checks.filter((c) => c.status === 'fail')).toEqual([]);
    }
  });

  it('an instance instrumented in instrumentation.ts, or none at all, is not flagged', () => {
    const instance = clients(CLASS_STATIC.replace('instrumentRedis(Redis);', 'instrumentRedis(new Redis());'));
    expect(app(instance).build.next!.dataClients!.patchedInInstrumentation).toEqual([]);
    expect(app(instance).gaps.map((g) => g.id).filter((id) => id.startsWith('instrument-at-creation'))).toEqual([]);
    expect(app(nextApp({})).build.next!.dataClients).toEqual({ modules: [], patchedInInstrumentation: [] });
  });

  it('setup tells a Next app to instrument at creation, per client it uses; nothing for an app without clients', () => {
    const notes = planSetup({ dir: clients(CLASS_STATIC), install: false }).notes;
    const note = notes.find((n) => n.startsWith('Data clients'))!;
    expect(note).toContain('Data clients (ioredis, postgres): instrument each client where it is created, in the module that creates it');
    expect(note).toContain('`instrumentRedis(new Redis(url))` (@getargus/node/redis), `instrumentPostgres(postgres(url))` (@getargus/node/postgres)');
    expect(note).toContain('Not from instrumentation.ts');
    expect(note).toContain('Found in instrumentation: instrumentRedis(Redis) at src/instrumentation.ts:7.');
    expect(planSetup({ dir: nextApp({}), install: false }).notes.some((n) => n.startsWith('Data clients'))).toBe(false);
  });
});
