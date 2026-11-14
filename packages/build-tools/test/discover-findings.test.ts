/**
 * Discovery findings of the first real integration (a Next + tRPC + BullMQ monorepo): Edge code
 * that is not Edge, an onError that composes Argus' handler, a worker image that runs its sources.
 */
import { utimesSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { clearParseCache } from '../src/setup/ast';
import { discover, type AppReport } from '../src/setup/discover';
import { staticChecks } from '../src/setup/doctor';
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

describe('Next Edge code', () => {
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

describe('tRPC onError that composes createTrpcOnError', () => {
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
