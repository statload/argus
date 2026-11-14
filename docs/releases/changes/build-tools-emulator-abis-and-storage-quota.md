---
packages: [build-tools]
type: feature
wire: false
commits: []
---
Android builds no longer upload the native libraries of the emulator-only ABIs (`x86`, `x86_64`): they were 47 % of
a measured React Native build (314 of 671 MB) and a phone never reports a frame from them. The Gradle task and
`argus-build upload android --native-libs` print how many were left out and their size; `--include-emulator-abis`
(or `ARGUS_EMULATOR_ABIS=include`) uploads them as before. The upload output also says how many files the project
already stores (same bytes: not sent again), which builds the server's artifact storage quota evicted to make room
(docs/adr/0034), and how much of the quota the project uses.
