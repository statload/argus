---
packages: [browser, node, build-tools]
type: feature
wire: false
commits: [2197cdb]
---
The Next.js integrations pick up the build's artifact set id by themselves: `initClient()` from `@getargus/browser/next` defaults `artifactSetId` to `process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID`, and `register()` from `@getargus/node/next` and `@getargus/node/next-edge` to `process.env.ARGUS_SERVER_ARTIFACT_SET_ID`. `withArgus` (`@getargus/build-tools/next`) already puts both into Next's `env`, so instrumentation files need no wiring; an explicit `artifactSetId` option still wins. When `@getargus/node` is listed in `serverExternalPackages` (or `experimental.serverComponentsExternalPackages`), Next does not compile it and cannot inline the id: `withArgus` now warns once per build with the two ways out, and `register()` then reads the server's real environment.

Upgrade: hand-written `artifactSetId: process.env.…` lines in `instrumentation.ts` / `instrumentation-client.ts` can be removed (they still work). If you keep `@getargus/node` external, pass `register({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID })` yourself or set that variable in the server's environment, otherwise server errors are not symbolicated.
