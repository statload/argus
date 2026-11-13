---
packages: [core, react-native, expo]
type: fix
wire: false
commits: [3f7b11d]
---
The native bridge type has one definition: `NativeBridgeModule` in `@getargus/core` (exported together with `NativePerformanceModule`, `NativeRunInfo`, `NativeContextPatch`, `NativeCaptureHealth`, `NativeDrainedReport`, `NativeAppStartTiming` and `NativePerformanceSample`). `NativeModuleLike` in `@getargus/react-native` is now an alias of it, and `@getargus/expo` is compiled against it. The contract no longer uses index signatures, which the Expo module's interfaces could never satisfy, so `import * as ArgusNative from '@getargus/expo'; init({ dsn, native: ArgusNative })` type-checks without a cast.

Upgrade: a cast that was added to pass `@getargus/expo` as `native` can be removed. Passing `native` at all is only needed where the automatic `require` is not wanted (see the Metro fix).
