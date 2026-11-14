---
packages: [node, build-tools]
type: breaking
wire: true
commits: []
---
tRPC (`@getargus/node/trpc`, G9, ADR 0024). `createTrpcMiddleware(options)` and `createTrpcOnError(options)` take one
options object (pass the same to both): `classify(error, { path, type, code })` returns `'error'`, `'expected'`,
`'ignore'` or `undefined` (the default: codes in `TRPC_EXPECTED_CODES` are `expected`); `subject: (ctx) => ctx.userId`
records the call's user from tRPC's context on its span and everything inside it. Both are typed against tRPC 11
without a cast (`argus-build setup` no longer writes `as never`). The call span and its error carry `batch_index` (the
call's position in its HTTP batch); a call classified `expected` no longer marks its span `error`; a path the client
sent that is not a procedure name is not used as an event name (`trpc.unknown`); a subscription call gets no span (it
ended `ok` before the stream had run) — its errors are still captured through `onError`.

Upgrade: the options `expectedCodes`, `isExpected`, `expected` and `expectedLevel` are removed. `expected: 'ignore'`
→ `classify: (e, c) => (defaultTrpcClass(c) === 'expected' ? 'ignore' : undefined)`; `isExpected: fn` →
`classify: (e) => (fn(e) ? 'expected' : undefined)`; `expectedCodes: list` → `classify: (e, c) => (c.code &&
list.includes(c.code) ? 'expected' : 'error')`. Expected errors are always level `warning`.
