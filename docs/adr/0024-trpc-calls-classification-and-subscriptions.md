# ADR 0024 — tRPC: one call is one unit of evidence; the app classifies its failures; subscriptions are not instrumented

Status: accepted · 2026-11-14 · Scope: G9 (`docs/scope/p4-saglamlastirma-kapsam.md`) · Builds on ADR 0011 (causal
graph, addendum 1: an error and the request it came from) · Code: `packages/sdk-node/src/trpc.ts`,
`packages/sdk-core/src/request-link.ts` (`RequestIdentity.call`), `crates/analysis/src/causal/{graph,rules}.rs`
(`procedure_call`, `procedure_call_ambiguous`) · Proof: `packages/sdk-node/test/trpc.real.test.ts`,
`crates/analysis/src/causal/graph/tests.rs` (`the_calls_of_one_batch_…` and the tests after it),
`scripts/trpc-load-e2e.sh` + `scripts/trpc-load-check.py` (VERIFICATION key G9-LOAD)

## The problem

tRPC's `httpBatchLink` sends the calls of one tick as **one** HTTP request; the server answers with one response that
holds one result per call. Until now Argus knew three things about such a request: its client `network` span, the
server handling span, and one child span per procedure (`createTrpcMiddleware`). What it did not know was which
**client** error belonged to which call:

* every `TRPCClientError` of a batch holds the same `Response` (`meta.response`), so the SDK stamps all of them with
  the same request span — correct, and not enough;
* in the causal graph, all failures recorded in one request span were **one failure unit**. Two failing calls in one
  batch therefore made each server error a cause of *both* client errors: the backend cause of `offer.quote`'s error
  shown as "`offer.submit` failed" as well;
* a batch whose calls all fail with `INTERNAL_SERVER_ERROR` is answered 500, the handling span is an error, and it
  became a failure unit of its own that joined every call's failure to every client error a second way.

The classification of expected errors was four options (`expectedCodes`, `isExpected`, `expected`,
`expectedLevel`), the user of a call could only be set by hand, and subscriptions got a span that ended `ok` as soon
as the stream was returned — a lifecycle the SDK never observed.

## Decision

### 1. A call is named on both sides by its procedure path

* Server: the middleware records `procedure_path`, `procedure_type` and `batch_index` (tRPC ≥ 11 passes
  `batchIndex` to middlewares) on the call span and on the error reported in it. A path that is not a procedure name
  (`[A-Za-z0-9_$-]` segments joined by `.`) is client-chosen text from the URL and is used neither as an event name
  nor as an attribute (`trpc.unknown`).
* Client: when the SDK stamps a tRPC client error with its request because it holds the batch `Response`
  (`meta.response`, object identity, ADR 0011 addendum 1), it also writes `attributes.procedure_path` from the error
  shape the server sent for that call (`data.path`, `[\w$.-]{1,200}`). Nothing else is read; an app attribute of the
  same name wins; an error that names its request otherwise (a network failure: the rejection is the cause) or not
  at all (body not JSON) names no call. This is `@getargus/core`, so browser, React Native and Node clients behave
  the same.
* The batch index is **not** sent by the client: tRPC gives the client no reliable way to know it (the link chain may
  reorder, `maxItems` splits batches, and with a transformer the error shape is a new object). The path is what both
  sides know exactly.

### 2. The causal graph splits a request by call

* The client errors recorded in one request span that carry a procedure path are one failure unit **per path**.
  Failures without a path, and the request's own failure, stay one unit as before (older SDKs, an `errorFormatter`
  that drops `path`).
* A failure inside a call span travels to the unit of the same path — rule `procedure_call` (proven) when the call
  span failed or holds the integration's outcome report (`mechanism: trpc`, also for an error classified
  `expected`) and is a direct child of the handling; the handling's own status does not matter (a mixed batch is
  answered 207). It reaches no other call's client error. If no client error names the call, it reaches only the
  request's own failure, if any.
* Several client errors with the same path (the procedure was called twice in one batch): `procedure_call_ambiguous`
  (inferred) — the path names the procedure, not which of its calls.
* A handling that failed **only** because calls inside it failed (no failure recorded in the handling itself) is not
  a failure unit: it is where their failures pass through. An error recorded in the handling outside any call
  (`createContext` threw, the batch could not be parsed) is a failure of the whole request and reaches every call.

### 3. Classification: one function

```ts
createTrpcMiddleware({ classify, subject }) / createTrpcOnError({ classify, subject })   // the same object for both
classify?: (error, { path, type, code }) => 'error' | 'expected' | 'ignore' | undefined
```

`error` — a server fault, unhandled, level `error`, the call span `error`. `expected` — an answer the app meant to
give (validation, auth, a business rule), handled, level `warning`, the span not failed. `ignore` — nothing recorded;
the span still carries `trpc_code`. `undefined` (or a `classify` that throws) keeps the default: the codes in
`TRPC_EXPECTED_CODES` (4xx-like) are `expected`, everything else `error`. The four previous options are removed
(0.x, no consumer used them; the change record says how to translate them). A business rule thrown as a plain domain
error is `classify: (e) => e.cause instanceof DomainError ? 'expected' : undefined`.

`subject: (ctx) => ctx.userId` reads the call's user out of tRPC's context — the only per-request source of truth the
middleware has — and puts it on the call's span and everything recorded inside it. Nothing else of the context and
nothing of the input is ever read.

### 4. Subscriptions: not instrumented, said so

tRPC 11 subscriptions run over SSE (`httpSubscriptionLink`) or WebSocket (`wsLink`, `applyWSSHandler`). Their
lifecycle — connect, each event, reconnect with `lastEventId`, server-side `maxDurationMs`, client abort, the
connection dropping — happens after the procedure has returned its async iterable / observable, outside anything a
middleware or `onError` can bracket.

Decision: **not supported** as a lifecycle. The middleware passes a subscription call through without a span (it
used to emit one that ended `ok` immediately); an error tRPC reports through `onError` for a stream (SSE: in
`formatError` of the stream producer; WebSocket: the adapter's `onError`) is captured like any other, with its
path, type `subscription` and the user from the context. Tested for SSE with the real adapter; the WebSocket adapter
is not tested.

Why not build it: the consumer (SNK) uses no subscription (four apps, `httpBatchLink` / `httpLink` only), a
correct lifecycle needs per-event spans or counters and a reconnect identity that tRPC does not expose to
middlewares, and a half-observed stream would be read as a full one. Revisit when an app needs it; the design
would hook the iterable the procedure returns, not the middleware.

## What this does not do

* **A body that is not JSON** (a proxy's HTML 502) fails inside tRPC's `res.json()`; the `TRPCClientError`'s cause
  is a `SyntaxError` that holds no reference to the `Response`, so the error is not stamped with its request (the
  `network` event still records the 502). Linking it would mean wrapping `Response.prototype.json` — not done.
* **A client timeout through the tRPC signal** (`query(input, { signal: AbortSignal.timeout(…) })`): tRPC 11.28
  combines the call signals into a new controller and aborts it without the reason, so `fetch` rejects with
  `AbortError` and the request is recorded as `cancelled`, the error not stamped. A deadline set on `fetch` itself
  (tRPC's `fetch` option) is recorded as `timeout` and stamped.
* **A connection lost under a batch** fails every call with the same socket error: one error event (the shared cause
  carries one capture id), stamped with the request, naming no call.
* `httpBatchStreamLink` (streamed batch responses) is not tested.
