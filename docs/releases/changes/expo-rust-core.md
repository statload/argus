---
packages: [expo, react-native]
type: feature
wire: false
commits: [6dcdc17, b6492fb, 2cb4adb]
---
Opt-in Rust mobile core. The `@getargus/expo` config plugin takes `rustCore` (default `false`) and `environment` (environment of the crash reports native code queues itself; only read with `rustCore`). With `rustCore: true` the prebuilt core is linked (podspec / Gradle only then; an app that does not opt in adds nothing to its binary), Swift and Kotlin open the core's queue file, and `@getargus/react-native` detects that queue during `init` and uses it instead of SQLite / MMKV, so JavaScript events and crash reports share one queue. An app without a `beforeSend` hook gets its crash reports scrubbed and queued by the core at the next launch, before JavaScript starts; with a hook they keep going through JavaScript. Native code moves nothing until a JS SDK has claimed the queue, and falls back to the existing path whenever the core cannot be loaded or opened. The core implements the same scrubbing, fitting and batching as the TypeScript SDK and is checked against it with a shared conformance corpus.

Packaging: the published `@getargus/expo` now contains the prebuilt XCFramework and Android libraries (`native-core/`); `prepack` refuses to pack the package without them, so the tarball is considerably larger than 0.3.0.

Upgrade: nothing changes unless you set `rustCore: true` in the plugin options and make a new native build. With it on, crash reports of an app that sets `beforeSend` still wait for JavaScript.
