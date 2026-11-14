---
packages: [node, build-tools]
type: feature
wire: false
commits: []
---
A Node service without Next.js can be proven on every release too (docs/adr/0038 "A Node service without Next.js").
`@getargus/node` exports `handleVerifyRequest(req, res, next?)`: put `if (handleVerifyRequest(req, res)) return;`
first in an `http` request handler, or `app.use(handleVerifyRequest)` in Express / Connect. On
`GET /api/argus-verify?nonce=<token>` it reports one error carrying the token through the SDK (the token kept as the
Next.js check route keeps it: `[A-Za-z0-9-]`, at most 64 characters) and answers 500. For every other request, and
for every request while `ARGUS_VERIFY` is not `1` or the SDK is disabled, it does nothing (returns false, calls
`next()` when given) and the app answers as it always does. It never throws, installs no listener and changes no exit
code.

`argus-build verify --release <r> --platform node --app-url <url>` works against it: without a Next.js check route
in `--dir` the probe still registers the canary and calls the app; the source line of that canary is the SDK's, so
the "source line" check is skipped with that reason (the server's `symbols` part judges the app's own errors).
`--check-path <path>` calls another path (an Express mount: `app.use('/internal', handleVerifyRequest)` and
`--check-path /internal/api/argus-verify`). A 404 from the check route now names both ways to add it. The browser
part still needs the Next.js check page.
