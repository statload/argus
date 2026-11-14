---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build discover` / `doctor` / `setup` read three shapes of a real Next + tRPC + BullMQ monorepo correctly:

- A Next middleware that declares `export const config = { runtime: 'nodejs' }` (Node middleware, Next 15.5+) is
  no longer reported as Edge code, so doctor no longer fails with `next:edge not connected` for an app that has no
  Edge code. A build's `.next/server/middleware-manifest.json` (it lists Edge code only) is read too: one no older
  than the middleware that has no Edge middleware settles a middleware that declares nothing, and Edge entries in
  it are reported. A middleware with no declaration (Next's default), `runtime: 'edge'`, or route files with
  `runtime = 'edge'` are still reported; a declaration in the source wins over a build, which can be stale.
- A tRPC adapter whose `onError` is a callback of its own that passes its argument on to the SDK's handler
  (`onError: (opts) => { argusOnError(opts); log(opts) }` with `const argusOnError = createTrpcOnError(…)`, or
  `createTrpcOnError(…)(opts)` inline, also as a method or a named function) is reported as connected. A callback
  that does not make that call stays "other".
- A Node service's artifact need is decided by what its Dockerfile's final stage runs (the stage `docker build`
  produces; CMD / ENTRYPOINT inherited from the stage it is built FROM; `npm|pnpm|yarn [run] <script>` followed
  into package.json; `Dockerfile.dev` / `.test` / `.local` are not production): sources run by tsx / ts-node / bun
  or by node itself give "no build step: source is run directly, no artifact needed", compiled output run by node
  without `--enable-source-maps` gives "missing". Package scripts alone stay "undetermined" when they disagree;
  `scripts.dev` is never taken as production.
- For Next apps that load `ioredis`, `postgres`, `pg` or `bullmq`, `setup` adds a note: instrument each client
  where it is created, in the module that creates it (`instrumentPostgres(postgres(url))`,
  `instrumentRedis(new Redis(url))`), not with a class- or module-level patch from `instrumentation.ts`, which Next
  bundles apart from the route handlers. `discover` lists those modules and such patches under
  `build.next.dataClients`; `doctor` warns (never fails) on a class-level `instrumentRedis(Redis)` /
  `instrumentPg(pg)` / `instrumentBullmq(bullmq)` reached from `instrumentation.ts`, with the instance-level fix.
