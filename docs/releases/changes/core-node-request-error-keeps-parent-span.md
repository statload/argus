---
packages: [core, node]
type: fix
wire: false
commits: []
---
An error that came from an outgoing request that never got a response (a connection reset, a refused connection, a
DNS failure: `fetch` rejects, `http.request` emits `error`) is still placed in the trace where it happened. Such an
error is reported in the failed call's span (request-link, since 0.5.0), but without a parent: the span the call was
made in (the tRPC procedure, the request) was lost, so the error was cut off from its own request and the backend's
dependency context said `same_trace_only` while the causal graph found the call (full-stack scenario
`dep_http_reset`). A request link now carries the span the request was made in (`RequestIdentity.parent_span_id`)
and the captured error gets it as `parent_span_id`, like the call itself. A 5xx was not affected: the application
throws its own error in the procedure's span.
