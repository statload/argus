---
packages: [core]
type: feature
wire: false
commits: []
---
`getDiagnostics()`: the new problem `fatal_error_not_kept` (warning, iOS / Android) when the SDK reports
`fatal_delivery: "best_effort"`: the queue is in memory, so a fatal JS error is sent only if its request completes
within `fatalPersistTimeoutMs` before the app closes, and is lost otherwise. The fix names a durable queue
(`persist` on with expo-sqlite or react-native-mmkv, or the native queue). `argus-build doctor --diagnostics` lists it
like every other problem.
