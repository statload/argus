---
packages: [react-native]
type: fix
wire: false
commits: []
---
The first request of every app run now carries `traceparent` on Expo SDK 52+, whose global `fetch` is Expo's native
`expo/fetch` and never touches `XMLHttpRequest`. The SDK used to learn that from the first request — which therefore went
out untraced, so the backend failure behind an app's first (often most important) call could not be linked to the
client error. React Native's own fetch (`whatwg-fetch`, marked `fetch.polyfill`) still gets the header from the XHR
wrapper; any other fetch gets it through `init.headers`, and an XHR that carries such a call records under the same ids
(one header, one span). An aborted call on such a fetch is recorded as `cancelled` again: Expo's fetch rejects an
abort with "fetch failed: java.io.IOException: …" rather than an `AbortError`, so the request's signal now decides —
and a signal from `AbortSignal.timeout()` (reason `TimeoutError`) records `timeout`, not `cancelled`.
Both found on a physical phone (full-stack matrix, 2026-11-14).
