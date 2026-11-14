---
packages: [core, browser, node, react-native]
type: feature
wire: true
commits: []
---
`withOperation(name, fn, { critical, attributes, errorCode, expected })` records one run of a business flow around
a function, sync or async: returning / resolving is `<name>.completed`; throwing / rejecting is `<name>.failed`
with `error_code` (default: the error's own string `code` when it reads as a code) and the error captured once,
except an `expected` rejection (a business rule: failed with its code, no error event, so no issue); an
`AbortError` is `<name>.cancelled`. What `fn` returns or throws reaches the caller unchanged — the same value, the
same error object, a synchronous throw stays synchronous, no rejection added or swallowed; a result `fn` sets
itself (`op.fail('CODE')` for a failure it returns) wins. On Node `fn` runs in `runWithContext({ operation_id })`,
so errors and spans inside carry the id; on React Native the run is mirrored into the native context like
`startOperation` (`fn` may `await op.persisted`). Named after `withSpan` (a function run inside a span):
`startOperation` stays the handle for a run that does not fit one function. The arguments are `(name, fn, options?)`
rather than `withSpan`'s `(name, options, fn)` because the options are optional here; there is no option for a
result-shaped failure, since `op.fail` inside `fn` already says it without a second way. Wire: every operation start
and result event now carries `attributes.operation_started_at`, the run's start (RFC 3339, UTC, milliseconds — the
start event's `occurred_at`), set after the app's attributes, so a run whose start event was lost still has an
exact window (docs/adr/0013 SDK note 1; wire-v1 "Operations"). The core README has a recipe for one flow across
device, API and worker.
