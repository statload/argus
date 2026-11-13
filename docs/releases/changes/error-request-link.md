---
packages: [core, browser, react-native]
type: feature
wire: true
commits: [88dc292]
---
An error now carries the `trace_id` and `span_id` of the client request it came from, when the SDK can prove it by object identity: the error an instrumented `fetch` rejected with, an error whose `cause` chain holds that rejection or the `Response` / XHR, an error that holds the response (`response`, `request`, tRPC's `meta.response`), or one linked explicitly with the new `linkErrorToResponse(err, res)` (exported from `@getargus/core`, `@getargus/browser` and `@getargus/react-native`) or `captureException(err, { response })`. Nothing is linked by time or order, and a cancelled request (`AbortError`) is never the source. Every client request now has ids of its own; a request whose `traceparent` was not sent (host not a propagation target, or the app set its own) carries `attributes.trace_propagated: false`. Fix in the same change: the fetch wrappers no longer attach a handler to the caller's promise, which had hidden the failure of an un-awaited `fetch` from `unhandledrejection`.

Wire: `trace_id` / `span_id` on such errors and on every `http.client` event, plus `attributes.trace_propagated: false` (wire-v1 §3 "Client requests and the errors they cause"; ADR 0011, addendum 1). All are existing fields or an attribute, so a server older than this repository's `main` stores them; the current server uses them to report the error as part of the request. 0.3.0 omitted the ids on requests that did not propagate `traceparent`.

Upgrade: un-awaited `fetch` failures that were silently swallowed on 0.3.0 now reach `unhandledrejection` and may appear as new errors.
