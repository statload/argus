---
packages: [node, build-tools]
type: fix
wire: false
commits: []
---
Next.js on Edge and with Turbopack (G8, `scripts/next-matrix.sh`). `@getargus/node/next` now resolves to the Edge
entry under Next's `edge-light` condition, so a root layout that renders `argusMetaTags()` builds when a page below
it uses `export const runtime = 'edge'` (before, `next build` failed with "Module not found: Can't resolve 'path'").
The instrumentation `argus-build setup` writes forwards Edge request errors to `@getargus/node/next-edge` too
(before, render errors of Edge pages were dropped without a trace), and `argus-build discover` / `doctor` name an
instrumentation that only forwards on Node as the gap `entry:next:edge-errors`. The Next upload skips source maps
that map nothing, which `next build --turbopack` writes for chunks that only re-export externals and which the
server refused, failing the whole server artifact set; and it follows a percent-encoded `sourceMappingURL`
(`%28app%29` for a route group), so those Edge chunks are uploaded with their maps. With `ARGUS_BIN` set, the `auto`
upload transport sent Turbopack's browser chunks to the `argus` CLI, which names a map after its own file, so no
browser frame of a Turbopack build resolved; `auto` now uploads such a plan over HTTP. The `serverExternalPackages`
message of `withArgus` is a note: Next 15.5 still compiles the instrumentation's `@getargus/node/next`, so the server
set id is inlined (it said server errors would not be symbolicated). `argus-build setup` says when the app sets its
own Content-Security-Policy that the Argus origin must be in `connect-src`.

Upgrade: nothing is required. An app with Edge pages and an instrumentation from an earlier setup should add the
Edge branch to `onRequestError` (the `doctor` gap shows the snippet's file).
