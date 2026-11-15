---
packages: [react-native]
type: fix
wire: true
commits: []
---
A fatal JS error with an in-memory queue (`persist: false`, or no `expo-sqlite` / `react-native-mmkv` and no native
queue) is no longer handed to the framework's fatal handler as soon as it is in memory, where the runtime then ended
and the error was lost even with the network up (found in a real app, 2026-11-15; a durable queue kept it). The SDK
now flushes the queue within the same `fatalPersistTimeoutMs` bound (default 300 ms) and calls the previous handler
once that request settled or the bound passed, whichever is first; a durable queue is unchanged (written, then sent
on the next start). Such an error can still be lost when the request does not complete in time, and the SDK says so:
the new health capability `fatal_delivery` (`next_start` / `best_effort`, as `@getargus/node` has) and the new
`getDiagnostics()` problem `fatal_error_not_kept` (change record core-diagnostics-fatal-error-not-kept), which `argus-build doctor`
reports. A hand-over to the native module was not added: without the native queue (`rustCore`) the module has no
store for JS events, and adding one is a native change.
