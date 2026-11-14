# @getargus/expo

Native crash capture and performance timing for Argus on Expo / React Native. One Expo module that wraps

- **iOS** — [KSCrash](https://github.com/kstenerud/KSCrash) (pinned, MIT) for Mach exceptions, signals, C++ and
  Objective-C exceptions;
- **Android** — Argus' own `Thread.UncaughtExceptionHandler` plus the OS exit history
  (`ApplicationExitInfo`, API 30+) and OS native tombstones (API 31+);
- **both** — a pre-crash, per-run, checksummed context snapshot, so that nothing is asked of JavaScript at crash
  time;
- **both** — the native half of mobile vitals: process start time, launch classification (pre-warmed / background
  launch), warm starts and main-thread hangs. See [Performance](#performance).

No Sentry or other vendor telemetry SDK is used, wrapped or chained to. The module ships no `.so` of its own.

It is consumed by `@getargus/react-native`; applications normally do not call it directly.

> **Status:** run in `examples/rn-expo` Release builds on the iOS 26.4 simulator, Android API 34 / API 29 emulators
> and one physical Android phone (General Mobile G510, API 31): the crash matrices, OTA and the Rust-core device check
> pass (`scripts/ios-crash-matrix.sh`, `android-crash-matrix.sh`, `ota-test.sh`, `mobile-core-device-check.sh`).
> Never on a physical iPhone. Versions and evidence: [`docs/VERIFICATION.md`](../../docs/VERIFICATION.md). The
> [Verification status](#verification-status) section below is the record of the checks made before any device run.

## Requirements

| | |
|---|---|
| Expo SDK | 57 (`expo-modules-core` 57.x) |
| React Native | 0.86, New Architecture |
| iOS | 16.4+ (same floor as `ExpoModulesCore`) |
| Android | minSdk 24; exit history needs API 30, native tombstones API 31 |
| Build type | development or release build. **Not Expo Go** (it contains no third-party native modules). |

## Setup

```jsonc
// app.json
{
  "expo": {
    "plugins": [
      ["@getargus/expo", { "release": "app@1.2.0+34" }]
    ]
  }
}
```

### Symbols upload from the build (`uploadSymbols`, default on)

Every Release build uploads its own symbols, with no manual step (ADR 0020):

* **iOS**: the plugin exports `SOURCEMAP_FILE` in "Bundle React Native code and images" and adds a last run-script
  phase "Argus: build identity and symbols". It gives the build a new artifact set id in the built Info.plist (before
  code signing) and uploads the app's dSYM, `main.jsbundle` and its Hermes-composed map.
* **Android**: `app/build.gradle` applies `@getargus/expo/android/argus.gradle`. Each non-debuggable variant gets a
  new id merged into the manifest and `argusUpload<Variant>` (run before `assemble<Variant>` / `bundle<Variant>`)
  uploads the R8 mapping, the Hermes map + bundle, and the merged `.so` files that carry DWARF or a symbol table.
* Both run on `expo run:ios --configuration Release`, `expo run:android --variant release`, plain `xcodebuild` /
  `gradlew`, CI and EAS Build. Both need `@getargus/build-tools` installed in the app.

| Build environment | Meaning |
|---|---|
| `ARGUS_URL`, `ARGUS_UPLOAD_KEY` | server and upload key. Only read by the build; never written into the app. EAS: environment variables of the profile's environment, the key with secret visibility |
| `ARGUS_SYMBOL_UPLOAD` | `auto` (default: one warning when not configured or when the upload fails, the build continues), `required` (fail the build), `off`. The plugin's `uploadSymbols: 'required'` sets the default |
| `ARGUS_ARTIFACT_SET_ID_IOS` / `_ANDROID` | use this id instead of a generated one (one id = one build) |
| `ARGUS_NATIVE_LIBS` | `debug` (default), `all`, `none` |

What a build uploaded is in `.argus/builds/<platform>.json` (git-ignored). For EAS add
`"eas-build-on-success": "argus-build eas-build-hook"` to `package.json`: it confirms the set is ready on the server
and uploads again if the build step could not. OTA updates: `npx argus-build eas-update --platform all -- --branch
production --environment production` (export with fresh ids, publish those bytes, upload their maps). Was a crash
symbolicated, and if not, why: `npx argus-build verify --event <id>` (read key in `ARGUS_API_KEY`).
`uploadSymbols: false` restores the manual flow below.

Autolinking does the wiring that needs code: `expo-module.config.json` registers the iOS
`ExpoAppDelegateSubscriber` and the module classes, and `ArgusObservabilityPackage.kt` is discovered as an Expo
`Package` that provides an `ApplicationLifecycleListener`. Nothing has to be added to `AppDelegate` or
`MainApplication` in an app created from the Expo template.

The **config plugin** does the one thing autolinking cannot: it gives native code its build identity *before
JavaScript exists*.

| Plugin prop | Env override (wins) | Info.plist | AndroidManifest `<meta-data>` |
|---|---|---|---|
| `artifactSetId`, `ios.artifactSetId`, `android.artifactSetId` (with `uploadSymbols` the build generates one when none is given) | `ARGUS_ARTIFACT_SET_ID_IOS` / `_ANDROID`, then `ARGUS_ARTIFACT_SET_ID` | `ArgusArtifactSetId` | `dev.argus.ARTIFACT_SET_ID` (with `uploadSymbols`: `${argusArtifactSetId}`, filled by Gradle) |
| `uploadSymbols` (`true` default, `'required'`, `false`) | `ARGUS_SYMBOL_UPLOAD` | — | — |
| `release` | `ARGUS_RELEASE` | `ArgusRelease` | `dev.argus.RELEASE` |
| `enabled` (default `true`) | — | `ArgusNativeCaptureEnabled` | `dev.argus.NATIVE_CAPTURE_ENABLED` |
| `ios.maxCrashReports` (1–50, default 10) | — | `ArgusMaxCrashReports` | — |
| `rustCore` (default `false`), see [Rust core](#rust-core-opt-in) | `ARGUS_RUST_CORE` (`1` / `0`) | `ArgusRustCoreEnabled` | `dev.argus.RUST_CORE_ENABLED` |
| `environment` (only read with `rustCore`) | `ARGUS_ENVIRONMENT` | `ArgusEnvironment` | `dev.argus.ENVIRONMENT` |

- `artifactSetId` must match `docs/protocol/artifacts-v1.md` (`[A-Za-z0-9._:-]`, ≤ 128); the plugin fails the
  prebuild otherwise. It is the id generated at build start (`argus artifacts new-id`), so CI normally injects it
  through the environment. Without it capture still works, but a crash before JS cannot be tied to an exact
  artifact set (the plugin warns once).
- If `release` is omitted native derives `<bundle id / package>@<version>+<build>`.
- No DSN, ingest key or endpoint is ever written to native configuration.
- Android string values are stored with an `argus:` prefix because aapt coerces numeric-looking meta-data
  (`"1.10"` → `1.1`); native strips it.

Bare React Native apps that do not use `ExpoAppDelegate` / `ApplicationLifecycleDispatcher` still get capture, but
only from the moment JS calls `install()` (`RunInfo.installed_before_js === false`). Call
`ArgusNative.ensureStarted(origin: .appLaunch)` (Swift) / `ArgusCapture.start(application, "app_launch")` (Kotlin)
from your own launch code to get pre-JS capture there.

## JavaScript surface

All types live in [`src/types.ts`](./src/types.ts).

```ts
import {
  install, getRunInfo, persistContext, resetIdentity,
  drainReports, ackReports, getCaptureHealth, isAvailable,
} from '@getargus/expo';

install(options?: InstallOptions): Promise<RunInfo>
getRunInfo(): Promise<RunInfo>                                   // installation_id, native process_run_id
persistContext(context: ArgusContext, options?: { critical?: boolean }): Promise<PersistContextResult>
resetIdentity(): Promise<PersistContextResult>                   // logout
drainReports(): Promise<DrainedReport[]>
ackReports(ids: string[]): Promise<void>
getCaptureHealth(): Promise<CaptureHealth>
isAvailable(): boolean

// Performance — synchronous (JSI), see "Performance"
getAppStartTiming(): AppStartTiming | null
startHangMonitor(options?: { thresholdMs?: number; severeMs?: number }): boolean
stopHangMonitor(): void
takePerformanceSample(): PerformanceSample | null
```

The module object satisfies `NativeBridgeModule` of `@getargus/core` — the one definition of what
`@getargus/react-native` accepts as `init({ native })`. `typetest/bridge-contract.ts` (part of `pnpm typecheck`,
not published) fails to compile when the two drift apart; `@getargus/core` is a type-only devDependency for it.

Every native function hands off to a private serial queue (iOS) / single-thread executor (Android); none of them
does file IO on the JS thread or the main thread.

### `persistContext`

Patch semantics: a string sets a field, `null` (or `""`) clears it, an absent key is left unchanged.
`process_run_id`, `identity_epoch`, `context_revision` and `updated_at` are owned by native code.

| Call | Promise resolves | Reaches disk |
|---|---|---|
| `persistContext(ctx)` | once accepted in memory (`durable: false`) | within `contextDebounceMs` (default 500 ms, clamped 50–5000). The first pending update starts the timer; later updates ride along and never push the deadline out. |
| `persistContext(ctx, { critical: true })` | **only after** the snapshot was written and synced (`durable: true`); rejects with `ERR_ARGUS_PERSIST` if the write fails | before the promise resolves |
| any call that changes `subject_id` | as `critical` | before the promise resolves; `identity_epoch` is bumped first |
| `resetIdentity()` | as `critical` | epoch is advanced first, then `subject_id`, `session_id`, `operation_id` are cleared |

"Synced" means `fsync` (`F_FULLFSYNC` for critical writes on iOS, `FileChannel.force(true)` on Android). Whether
that survives power loss on a particular device is a separate measurement (RFC §6) and is not claimed here.

A crash inside the debounce window yields the **last valid persisted revision**, never a guess, and the report says
so: `crash_context.uncertain = true`, `uncertain_reasons: ["context_newer_than_persisted"]`. This works because the
newest in-memory revision is published through a crash-safe side channel during normal execution (KSCrash's mmap'd
user-info store on iOS; an `AtomicLong` read by the handler on Android).

The sidecar holds identifiers only (five strings, 1 KiB, written on the hot path). What the user *did* before the
crash — the flight recorder — and the feature flag evaluations in effect are not in it: `@getargus/react-native`
mirrors them to its own store under the same `process_run_id` and joins them to the drained report on the next
launch (`docs/adr/0015-flight-recorder-and-flags.md`). This module needed no change for that.

### `drainReports` / `ackReports`

`drainReports()` returns every report left by **previous** runs, each already shaped as a wire-v1 crash event
fragment:

```jsonc
{
  "event_id": "bf301448-832f-5a0e-8ebb-14aa17d2b7ed",
  "occurred_at": "2026-11-12T12:13:39.610Z",
  "process_run_id": "ece415d1-…",        // the CRASHED run; absent only if it could not be identified
  "session_id": "…", "operation_id": "…", "subject_id": "…",   // from that run's sidecar; absent if unknown
  "artifact_set_id": "…", "release": "…",
  "platform": "ios",
  "device": { "os": "iOS", "os_version": "19.1", "model": "iPhone17,1", "arch": "arm64" },
  "app": { "version": "1.2.0", "build": "34" },
  "report": { "format": "kscrash_json", "version": "3.9.0", "payload": { /* raw */ } },
  "crash_context": {
    "context_revision": 2, "context_persisted_at": "2026-11-12T12:13:39.604Z", "identity_epoch": 1,
    "collector_report_id": "2D0AE353-…", "installation_id": "3e0048de-…", "uncertain": false
  },

  // not wire fields — for the consumer's counting logic, strip before sending:
  "disposition": "crash",                 // crash | duplicate | observation
  "duplicate_of_event_id": "…",           // only for duplicate
  "uncertain_reasons": ["…"],             // only when crash_context.uncertain
  "report_trimmed": true                  // iOS only, see below
}
```

- `event_id = UUIDv5(6ba7b811-9dad-11d1-80b4-00c04fd430c8, "<installation_id>/<process_run_id>/<collector_report_id>")`
  with the literal `unknown` in place of an unidentified run. It is derived from data stored *in* the report, so
  draining twice — in the same process or after any number of restarts — returns the same ids.
- Draining is read-only. **A report leaves the device only through `ackReports(ids)`**, which the consumer calls
  for ids the server answered `accepted` / `duplicate` / terminal `rejected`. A lost ACK therefore just means the
  report is drained and sent again with the same `event_id`.
- The only other ways a report disappears are the bounded stores below (oldest dropped first, counted in
  `getCaptureHealth().counters`).

`disposition` tells the consumer how to count:

| disposition | Meaning | Produced by |
|---|---|---|
| `crash` | one crash occurrence | KSCrash report; Android uncaught record; exit-info `CRASH` with no captured counterpart; exit-info `CRASH_NATIVE` without tombstone; a native tombstone |
| `duplicate` | same crash as `duplicate_of_event_id` — must **not** become a second crash | exit-info `CRASH` proven to match an uncaught record (`payload.matched_uncaught_event_id` is set); the exit-info companion of a shipped tombstone |
| `observation` | abnormal process end that is **not** a crash, or an unprovable match | `ANR`, `LOW_MEMORY`, `SIGNALED`, `EXCESSIVE_RESOURCE_USAGE`, `INITIALIZATION_FAILURE`; ambiguous exit-info/uncaught match (`uncertain: true`) |

Ordinary exits (`USER_REQUESTED`, `USER_STOPPED`, `EXIT_SELF`, `PACKAGE_UPDATED`, `PERMISSION_CHANGE`,
`DEPENDENCY_DIED`, `FREEZER`, `OTHER`, `UNKNOWN`, …) are not reported at all; they only bump
`counters["exit_ignored:<REASON>"]`.

### `getCaptureHealth`

`capabilities` (`ios_kscrash`, `android_uncaught`, `android_exit_info` = API ≥ 30, `android_tombstone` = API ≥ 31),
`pending_report_count`, `crash_store_bytes` (collector store, context sidecars, total), `last_context_persist_at`,
`context_revision` vs `persisted_context_revision`, `counters`, and the last 8 native errors.

Scrubbing: what is masked by default (credentials, secrets after their name, e-mail, cards, phones, identity numbers,
IBANs, IP addresses, URL queries) and how to add your own rules (`scrub`, `beforeSend`) — see `@getargus/core`'s
README, "Scrubbing". The same rules run in JavaScript and in the Rust core before anything is stored and again in the server.

## Performance

The native half of the SDK's mobile vitals (`@getargus/react-native`, "Mobile vitals"). The module measures and
answers; it never sends, persists or samples anything itself. The four functions are **synchronous**: the caller is
timing something, and an asynchronous hop would add the bridge's own latency to the number.

### App start

Recorded from the launch hook (the same one that starts crash capture), always, at no measurable cost: a few
timestamps and three notification observers (iOS) / one `ActivityLifecycleCallbacks` (Android).

| | iOS | Android |
|---|---|---|
| Process start | `sysctl` `KERN_PROC_PID` → `kinfo_proc.kp_proc.p_starttime` (wall clock, microseconds) | `Process.getStartElapsedRealtime()` — API 24, which is this module's `minSdk`, so there is no fallback path |
| Pre-warmed | `ActivePrewarm=1` in the process environment (iOS 15+ runs the process up to `main` ahead of the tap) | — |
| Launched in the background | `applicationState == .background` in `didFinishLaunching` | process importance is not `IMPORTANCE_FOREGROUND` in `Application.onCreate` (`ActivityManager.getMyMemoryState`) |
| Visited the background | `didEnterBackground` count | started-activity count returned to 0 (a configuration change is not counted) |
| First native frame | first `CADisplayLink` callback after the first `didBecomeActive` | first `Choreographer` frame after the first `onActivityResumed` |
| Warm start | `willEnterForeground` → first `CADisplayLink` callback after `didBecomeActive` | `onActivityCreated` (activity rebuilt) or `onActivityStarted` → first `Choreographer` frame after `onActivityResumed` |

`getAppStartTiming()` returns these as of the moment of the call (`since_process_start_ms`, `since_native_init_ms`,
`prewarmed`, `launched_in_background`, `background_count`, `foreground`, `first_frame_ms`, `launch_hook`). The first
call **consumes** the cold start: after a JS reload in the same process the answer carries `consumed: true`, and the
SDK reports no start. The module classifies nothing as "excluded" itself — it hands the facts to JS, which decides
(and documents) what is reported.

When the launch hook did not run (bare React Native without `ExpoAppDelegate` / `ApplicationLifecycleDispatcher`),
`launch_hook` is `false` and `launched_in_background` is absent: the process start time is still exact, but a
background launch cannot be told apart from a slow start.

### Main-thread hangs

Nothing runs until JS calls `startHangMonitor()`; `stopHangMonitor()` removes it again.

- **iOS** — one `CFRunLoopObserver` on the main run loop (all activities, common modes). Each activity is a point
  where the run loop is in control, so the time between two consecutive activities is one uninterrupted piece of
  work; the stretch between `beforeWaiting` and `afterWaiting` is sleep and is skipped. No thread, no timer: the
  cost is one clock read and one comparison per run-loop activity. Durations are exact.
- **Android** — one message posted to the main `Looper` every 100 ms while an activity is started; its lateness is
  the hang. No watchdog thread, and no `Looper.setMessageLogging` printer (that builds a string per message and
  there is only one slot, which other tools want too). Lateness under-reads the real block by up to 100 ms and
  never over-reads. ANRs proper (5 s, with a trace) are a different signal and already arrive through
  `ApplicationExitInfo`.

A stretch counts from `thresholdMs` (default 250), is `severe` from `severeMs` (default 2000), and anything of a
minute or more is discarded as a process that was not running (suspended, frozen, stopped in a debugger).
Measurement pauses in the background on both platforms. No stack is captured: these are counts and durations
(`count`, `severe_count`, `total_ms`, `max_ms`), not hang reports.

`takePerformanceSample()` returns the hangs and the warm starts since the previous call and starts over; it has one
consumer, the SDK, which calls it at screen boundaries.

iOS privacy manifest: the module reads the uptime clock to measure elapsed time
(`NSPrivacyAccessedAPICategorySystemBootTime`, reason `35F9.1`) and declares
`NSPrivacyCollectedDataTypePerformanceData` (not linked, not tracking, app functionality).

## How capture starts before JavaScript

| | Hook | Verified in |
|---|---|---|
| iOS | `ArgusAppDelegateSubscriber.subscriberDidRegister()` (earliest: "executed just before the main code of the app, thus even before any other `UIApplicationDelegate` function"), again idempotently in `application(_:didFinishLaunchingWithOptions:)` | `expo-modules-core@57.0.25` `ios/AppDelegates/ExpoAppDelegateSubscriber.swift`, `ExpoAppDelegateSubscriberRepository.swift` |
| Android | `ArgusApplicationLifecycleListener.onCreate(Application)` via `ArgusObservabilityPackage.createApplicationLifecycleListeners` | `expo-modules-core@57.0.25` `core/interfaces/{Package,ApplicationLifecycleListener}.java`; `expo@57.0.32` `ApplicationLifecycleDispatcher.kt`; discovery rule in `expo-modules-autolinking@57.0.17` `build/platforms/android/android.js` |

On the launch thread the module does only what must exist before anything else can crash:

- iOS: generate `process_run_id` in memory and install KSCrash (KSCrash's own install IO).
- Android: read three manifest meta-data values, create the run directory, pre-open the crash record file, install
  the handler.

Everything else — installation id, run descriptor, the first context snapshot (revision 1, with the build's
`artifact_set_id` / `release`, session and operation empty), retention — runs on the capture queue a moment later.
A crash inside that moment is still attributed to the right run and build: the run id and build identity travel in
the report itself (KSCrash `user` section / the Android record), and the report is flagged
`uncertain_reasons: ["context_missing"]`.

The native `process_run_id` is not the JS runtime id; a JS reload keeps the same process run.

## Rust core (opt-in)

`{ "rustCore": true }` links the **Rust mobile core** into the app and makes native code the owner of the event
queue. The core is one implementation — instead of one per language — of scrubbing, event fitting and limits, the
durable queue (order, TTL, size cap, drop priority) and delivery state, proven equal to the TypeScript SDK by a
shared corpus of 2362 cases (`fixtures/conformance`). Design, numbers and limits: `docs/adr/0009-mobile-rust-core.md`.

**Off by default.** Without the option nothing below applies and the app links none of it (the podspec vendors
the library and Gradle packages the `.so` files only when the plugin wrote `argus.rustCore` into
`Podfile.properties.json` / `gradle.properties`).

```jsonc
["@getargus/expo", { "artifactSetId": "…", "rustCore": true, "environment": "production" }]
```

What changes with it:

| | Without the core (default) | With `rustCore: true` |
|---|---|---|
| Where events wait | the JS SDK's queue (`expo-sqlite` / MMKV) | one file owned by native code, `…/argus/core/queue.log`; `@getargus/react-native` detects it and uses it (`storage: "native_core"`) — its `sqlite`, `mmkv`, `persist` and `spool` options are then ignored |
| A crash report of a previous run | waits in the collector's store until JS starts, drains it, scrubs it and queues it | **app without a `beforeSend` hook:** on the next launch native code turns it into a `crash` event, scrubs it and queues it — in the core, *before JavaScript starts* — and then deletes it from the collector's store. **App with a `beforeSend` hook, or with the flight recorder mirrored to SQLite / MMKV (the default when one of them is there):** unchanged, it goes through JavaScript — the hook sees it and the pre-crash context is joined there (and is queued in the same file) |
| Who sends | JavaScript (`fetch`) | JavaScript (`fetch`), unchanged |
| Added to the app | — | Android: one `.so`, 0.45–0.65 MB per ABI. iOS: about 0.6 MB of the executable (measured on the example app: see the ADR) |

- `environment` is what native code stamps on a crash report it queues itself; JS events keep the `environment` of
  `init()`. Set both to the same value.
- The first launch after enabling it moves nothing before JS: native code waits until a JS SDK that knows the
  native queue has claimed it once (`isNativeQueueEnabled()`), so an app whose JS bundle predates the feature never
  strands reports in a queue nobody reads.
- If the library is missing for the device's ABI (there is no 32-bit x86 build), cannot be opened, or the queue
  file is held by another process, the module runs exactly as without the core and `getCaptureHealth().core` says
  why: `{ enabled, available, abi_version, moved_reports, last_error, queue: { count, bytes } }`. Only the app's main
  process opens the queue.
- Still true with the core: nothing of it runs at crash time; delivery starts when JavaScript starts.

The JS functions `isNativeQueueEnabled` and `nativeQueuePut / Peek / Remove / Size / Prune` are the bridge
`@getargus/react-native` uses; apps do not call them.

Verification status of the core path: Release builds of `examples/rn-expo` on the iOS 26.4 simulator and an
Android 14 (API 34) emulator — the crash matrix gives the same result with the core on and off, and
`scripts/mobile-core-device-check.sh` passes on both (scrubbed in the queue before JavaScript, survives kills while
offline, delivered once, drop priority under a full queue). It has **not** run on a physical device.

The binaries are prebuilt and inside the npm package (`native-core/`, with `manifest.json`: sizes, sha256 and the
hash of the sources they were built from). A consumer app needs no Rust toolchain. Working from a source
checkout, build them with `scripts/mobile-core-build.sh`.

## iOS

KSCrash is installed with (see `ios/KSCrashCollector.swift`):

| Setting | Value | Why |
|---|---|---|
| `monitors` | `.machException, .signal, .cppException, .nsException` | fatal crashes only |
| not enabled | `.watchdog` (hangs), `.termination` (OOM / resource terminations), `.zombie`, `.userReported`, Profiler, MetricKit plugin | an OS kill is not a crash; no hang/profiling data |
| `enableMemoryIntrospection` | `false` | no object / string contents near registers |
| `enableQueueNameSearch`, `addConsoleLogToReport`, `printPreviousLogOnStartup`, `enableHangReporting`, `enableCPUExceptionReporting` | `false` | |
| `enableSwapCxaThrow` | `false` | RN/Hermes throw C++ exceptions on normal paths; the swap would capture a backtrace on every throw. Cost: a C++-exception crash shows the terminate-handler stack, not the throw site. |
| `enableCompactBinaryImages` | `true` | only images referenced by a backtrace (what symbolication needs); keeps reports far below 512 KiB |
| `installPath` | `Library/Application Support/argus/kscrash` | the KSCrash default is `Library/Caches`, which iOS may purge |
| `reportStoreConfiguration` | `maxReportCount = 10` (plugin: `ios.maxCrashReports`), `reportCleanupPolicy = .never` | size cap; we delete, not KSCrash |
| crash-time callbacks | **none** (`willWrite` / `isWriting` / `didWrite` left `NULL`) | no JS, Swift allocation, SQLite, mutex or network at crash time |

KSCrash force-enables its infrastructure monitors (system, application state, user info, resource snapshot) for
every configuration; with CPU reporting off they produce no reports of their own.

Correlation is data-only and prepared during normal execution:

- `userInfoJSON` (written into the report's `user` section at install) carries `argus_process_run_id`,
  `argus_artifact_set_id`, `argus_release`;
- KSCrash's per-key user-info API (an mmap'd sidecar that KSCrash stitches into the report when it is read)
  carries `argus_context_revision`.

At the next launch `drainReports()` reads the KSCrash report store, and for each report: takes
`user.argus_process_run_id` (fallback: the run whose descriptor recorded KSCrash's own `report.run_id`, flagged
`run_resolved_by_fallback`), loads **that run's** `run.json` + `context.bin`, and emits the raw KSCrash JSON as
`report.payload` with `report.version` = KSCrash's `report.version` field (`"3.9.0"` for 2.6.1) and
`collector_report_id` = KSCrash's `report.id`.

The payload is the report as KSCrash decodes it (timestamps normalised and sidecars stitched by KSCrash), with two
local reductions applied before it reaches JS:

- `crash.threads[].stack.contents` is removed. KSCrash writes this raw hex dump of ~240 bytes of stack memory for
  the crashed thread unconditionally; there is no switch for it in 2.6.1.
- `crash.threads[].notable_addresses` is removed (only present if introspection were ever enabled).

Registers, backtraces, binary images, error and system sections are untouched. If a payload still exceeds 448 KiB,
non-crashed threads are dropped and `report_trimmed: true` is set. Note that the *on-disk* KSCrash file still
contains the stack hex dump until the report is ACKed; the directory is app-private and excluded from backup.

`ackReports` deletes the KSCrash report, then calls `cleanupOrphanedRunSidecars()` (needed because we do not use
KSCrash's own send path).

The host app must not install a second KSCrash (the installation is process-global) and must not pin a different
KSCrash version in its Podfile.

## Android

### Uncaught exceptions (`ArgusUncaughtHandler`)

Installed with `Thread.setDefaultUncaughtExceptionHandler` at process start.

- **Prepared in advance:** file descriptor of `runs/<run>/uncaught.rec`, a 128 KiB buffer, the CRC object, pid,
  process name, build identity.
- **Fatal path:** one CAS (reentrancy guard) → bounded serialisation of the `Throwable` chain into the buffer
  (thrown + ≤ 8 causes, ≤ 128 frames each, message ≤ 2048 bytes, hand-rolled UTF-8, self-referential causes stop)
  → one `write` → one `fsync`. No coroutines, no JS bridge, no network, no locks.
- **Always delegates:** the previous handler is invoked from `finally`, even if our code throws (including
  `OutOfMemoryError`). A second crash while the first is being handled skips capture and goes straight to the
  previous handler. If there was no previous handler we just return. The process is never kept alive and the
  platform's termination behaviour is never altered.

Limits that are inherent and documented, not bugs:

- It is a Java-level handler, **not** a POSIX signal handler: C/C++ crashes never reach it.
- A thread with its own `Thread.setUncaughtExceptionHandler` bypasses the default handler.
- Under OOM the record may not be written (`getStackTrace()` itself allocates); the crash then surfaces only
  through exit-info.
- Crashes before `Application.onCreate` reaches the Expo dispatcher (static initialisers, `ContentProvider`s,
  `attachBaseContext`) are not seen by the handler; on API 30+ they still appear through exit-info.
- Handlers installed later (dev tooling, another SDK) wrap ours; the chain is preserved either way. The previous
  handler must not be another telemetry SDK's handler in the same runtime (RFC §6).

### Exit history and tombstones

On `drainReports()` (API 30+) the module reads `ActivityManager.getHistoricalProcessExitReasons` (newest 16),
keeps records newer than the stored cursor, and for each:

1. classifies the reason (`ExitInfoPolicy`): crash / observation / ignore;
2. joins it to a run by **pid + process name + run start ≤ exit time** (latest such run; never the live run);
3. for `REASON_CRASH`, checks whether our handler already captured it (`ExitInfoDedup.match`):
   - exactly one uncaught record with the same pid **and** process name, whose timestamp is within
     `[-2 s, +10 s]` of the exit timestamp, and whose run had started before the exit → **same crash**:
     `disposition: "duplicate"`, `payload.matched_uncaught_event_id` set;
   - a candidate with the same pid + process but outside that window (≤ 60 s), several candidates, or a candidate
     already matched → **ambiguous**: `disposition: "observation"`, `uncertain: true`,
     `uncertain_reasons: ["exit_match_ambiguous:…"]` — kept, but never a second crash;
   - no candidate → a crash our handler missed: `disposition: "crash"`.
   PID alone never matches. Records of already-ACKed uncaught crashes stay matchable through a small
   `uncaught.acked` marker.
4. for `REASON_ANR`, attaches the OS trace as `trace_text`, cut to 256 KiB;
5. for `REASON_CRASH_NATIVE` on API 31+, reads the tombstone from `traceInputStream` and emits it as a separate
   `android_tombstone_pb` report (`payload_b64`). The tombstone is then the crash and the exit-info record its
   `duplicate`, so one native crash is one crash. A tombstone larger than 352 KiB cannot be cut and is dropped
   (`counters.tombstone_unavailable`); the exit-info record is then the crash.

Reports are materialised as files first (deterministic names → idempotent), then the cursor
(`exit/state`, the newest processed timestamp) is advanced. After an ACK the file is gone and the cursor prevents
the record from being emitted again. On the very first run the cursor is set to "now", so exit records that
predate the SDK are never reported.

**16 KB page size:** this module contains only Kotlin/JVM code and ships no `.so`; there is nothing to align.

## Disk budget

Crash stores have their own quotas, separate from the SDK's SQLite spool (RFC §8). `getCaptureHealth()` reports
the effective totals.

| Store | Bound | When exceeded |
|---|---|---|
| iOS KSCrash reports | 10 reports (count-based; KSCrash has no byte cap) | KSCrash drops the oldest at next install |
| Android uncaught record | ≤ 128 KiB per run, one per run | serialisation stops, record flagged `truncated` |
| Android exit-info / tombstone reports | 32 files and 4 MiB | oldest dropped, `counters.exit_report_dropped_quota` |
| Context sidecar | 2 KiB per run (+ ~0.5 KiB descriptor) | — |
| Run directories | current run + 24 newest + any run with a pending report; nothing older than 14 days | pruned at launch and after ACK |

## Support matrix and honest limits

| Platform / failure | v1 coverage | Limit that is part of the claim |
|---|---|---|
| iOS native | KSCrash + exact dSYM (server side) for the crash types above | no complete stack is promised for OS kills / OOM; they are not reported as crashes |
| Android Java/Kotlin | own `UncaughtExceptionHandler` + R8 retrace (server side) | handler scope, startup and OOM limits above |
| Android C/C++ | **only the tombstone the OS provides, on Android 12+ / API 31+** | no NDK signal handler of our own; depends on tombstone availability and on the next launch |
| Android 11 / API 30 | exit reason and metadata from `ApplicationExitInfo` | not counted as C/C++ native stack coverage |
| Older Android | Java/Kotlin capture only | no OS exit history, no native tombstones |

The sentence the RFC fixes for product, onboarding and demo (§6):

> "Android native C/C++ crash raporları Android 12+ cihazlarda, OS tombstone'u mevcut olduğunda sonraki açılışta
> işlenir."
> — Android native C/C++ crash reports are processed on Android 12+ devices, at the next launch, when the OS
> tombstone is available.

Things this module does **not** claim:

- "Full native coverage", NDK crash capture on every Android version, or a report for every native crash.
- That an unclean previous session was a crash. Force-stop, OS kill, OOM/low-memory kill, ANR and crash are
  different things; only an OS-stated crash reason or a collector report produces `disposition: "crash"`.
- Live ANR detection. An ANR exit record is an observation after the fact.
- Delivery before the next launch. Reports are read at the next normal launch; if the user never opens the app
  again, the report is never sent.
- That the context is exact. The snapshot can lag the truth by up to the debounce window; the report states the
  revision, the persist time and `uncertain`.
- Symbolication. Payloads are raw; dSYM / R8 / tombstone parsing is the server's job.

Identity: `resetIdentity()` advances the epoch before clearing scope, a report is only ever joined with the sidecar
in its own run directory, and a slot whose embedded `process_run_id` differs from its directory is rejected — so a
new login is never written onto an older run's report. There is no global "last context" file.

## On-disk formats

Root: iOS `Library/Application Support/argus/` (excluded from backup), Android `<noBackupFilesDir>/argus/`.

```
installation_id                    lowercase UUID, created once
identity_epoch                     decimal counter (per installation)
runs/<process_run_id>/run.json     immutable run descriptor (pid, process, start time, device, app, build identity)
runs/<process_run_id>/context.bin  two ACTX slots (2048 bytes)
runs/<process_run_id>/uncaught.rec      Android: AUCR record, empty unless the run crashed
runs/<process_run_id>/uncaught.acked    Android: marker kept after ACK for exit-info dedup
kscrash/                           iOS: KSCrash install path (Reports/, Data/, Sidecars/, RunSidecars/)
exit/state                         Android: newest processed ApplicationExitInfo timestamp (ms)
exit/pending/<event_id>.json       Android: materialised exit-info / tombstone reports awaiting ACK
```

`installation_id`, `identity_epoch`, `run.json`, `exit/state` and pending reports are written tmp → `fsync` →
`rename`.

### `context.bin` — ACTX v1 (identical bytes on both platforms)

Two fixed 1024-byte slots. Little-endian.

```
offset size
0      4    magic "ACTX"
4      2    format_version (u16) = 1
6      2    reserved = 0
8      4    payload_len (u32), 36…1008
12     4    crc32 (IEEE / zlib) over bytes[4,12) ++ payload
16     …    payload, zero padded to 1024

payload:
  u64 context_revision      monotonically increasing per process_run_id, starts at 1
  u64 identity_epoch
  i64 updated_at_ms         unix ms when this revision was produced
  6 × (u16 byte_len, utf8)  process_run_id, session_id, operation_id, subject_id, artifact_set_id, release
                            empty = not known; ids ≤ 128 bytes, release ≤ 200 (cut on a code-point boundary)
```

- **Writer** alternates slots on every successful write (not by revision parity — debouncing skips revisions), so
  the slot holding the previous valid revision is never touched by the write in progress.
- **Reader** validates both slots (magic, version, length, CRC, embedded run id) and takes the one with the
  highest revision. A torn or corrupt slot costs at most the newest revision and sets
  `uncertain_reasons: ["torn_context_slot"]`. An unknown `format_version` is rejected, not guessed.

Golden vector (asserted by both the Swift and the Kotlin tests, generated independently with Python
`struct` + `zlib`): revision 258, epoch 2, `updated_at_ms` 1794477600120, run
`aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee`, session `s`, operation empty, subject `ğ`, artifact set `a-1`,
release `app@1+2` →

```
4143545801000000550000000297a3a002010000000000000200000000000000782d33cfa1010000
240061616161616161612d626262622d346363632d386464642d6565656565656565656565650100
7300000200c49f0300612d31070061707040312b32
```

### `uncaught.rec` — AUCR v1 (Android)

```
0   4  magic "AUCR"     4  2  version = 1     6  2  flags (bit0 = truncated)
8   4  body_len         12 4  crc32 over bytes[4,12) ++ body
16  …  body:
  i64 timestamp_ms, i32 pid, i64 context_revision_at_crash, i64 thread_id,
  str thread_name, str process_name, str artifact_set_id, str release, u8 exception_count,
  per exception: str class, u8 has_message, [str message], u16 frame_count,
    per frame: str class, str method, u8 has_file, [str file], i32 line
str = u16 byte_len + utf8
```

A record that fails the checksum (torn write at process death) can never become a report; it is renamed to
`uncaught.bad`, counted, and removed with its run directory.

## Pinned versions

| Component | Version | Where the API was verified |
|---|---|---|
| KSCrash | **2.6.1** (tag `2.6.1`, commit `c3882b4d`; report schema `3.9.0`). Podspec: `s.dependency 'KSCrash/Recording', '2.6.1'` | `Sources/KSCrashRecording/include/{KSCrash,KSCrashConfiguration,KSCrashCConfiguration,KSCrashReportStore,KSCrashMonitorType,KSCrash+UserInfo,KSCrashC}.h`, `KSCrashReportStore.m`, `KSCrashReportStoreC.m`, `KSCrashReportC.c`, `KSCrashReportVersion.h`, `Monitors/KSCrashMonitor_UserInfoStitch.m` |
| expo-modules-core | 57.0.25 (what `expo@57.0.32` depends on) | sources named in the tables above, plus `ios/Core/Promise.swift`, `ios/Api/Factories/AsyncFunctionFactories.swift`, `kotlin/objects/ObjectDefinitionBuilder.kt`, `kotlin/Promise.kt` |
| expo-modules-autolinking | 57.0.17 | `build/types.d.ts` (`apple.appDelegateSubscribers`, `modules`), `build/platforms/{android/android,apple/apple}.js` |
| ApplicationExitInfo | Android API 30 / 31 | compiled against `android.jar` API 35 |

Bumping KSCrash means re-reading those headers: the user-info API, the monitor set and the report-store API all
changed between 2.x minors.

## Verification status

> Superseded for device runs (2026-11-13): this section records the checks made **before** the first simulator /
> emulator / phone runs. Which checklist items have since run, and where: [`docs/VERIFICATION.md`](../../docs/VERIFICATION.md)
> and `docs/STATUS.md`. The items still open there are open.

At the time of writing, nothing here had run on an iOS or Android device, simulator or emulator. No `pod install`, Xcode app build or
Gradle build was performed (no Java/Gradle toolchain on the authoring machine).

What **was** executed, all outside the repo with throw-away harnesses:

| Check | Result |
|---|---|
| `ios/Core/*.swift` + `ios/Tests/*.swift` as a SwiftPM package on **macOS** (`swift test`) | 28 XCTest cases pass: codec round-trip, golden bytes, checksum failure, torn slot, truncated file, slot alternation, run-sidecar isolation, UUIDv5 vectors, KSCrash mapper, and the coordinator flow with a fake collector (critical-write contract, debounce bound, logout, drain idempotence across "processes", ACK, fallback join, uncertain flags, retention) |
| `swiftc -typecheck` of **all** `ios/**/*.swift` for `arm64-apple-ios16.4-simulator` against the **real KSCrash 2.6.1 headers** (hand-written module map) and a typecheck-only stub of `ExpoModulesCore` | passes. Proves the KSCrash Swift API names/types used here exist in 2.6.1. The Expo stub was transcribed from the 57.0.25 sources, so the module / subscriber files are checked for internal consistency only. |
| **Real KSCrash 2.6.1 end to end on macOS**: an executable linking KSCrash's `Recording` product plus this package's own `ios/Core` and `KSCrashCollector.swift`; crash, relaunch, drain, ACK | passes for: SIGSEGV (Mach exception), `NSException`, crash with a pending debounced update (`context_newer_than_persisted`), crash before the sidecar exists (`context_missing`, build identity still present), three restarts before draining (same `event_id`s), old run's `subject_id` not replaced by the next run's, ACK → store empty and KSCrash run sidecars cleaned. Confirmed in the real report: `user.argus_process_run_id`, stitched `user.argus_context_revision`, `report.version = "3.9.0"`, no `stack.contents`, compact `binary_images`, 12–18 KB payloads. |
| `kill -9` loop on macOS (25 iterations) while writing critical snapshots | every acknowledged revision was recovered; recovered revision always valid |
| Android `core/*.kt` + `ArgusUncaughtHandler.kt` + all JUnit sources with `kotlinc` 2.0.21 on a JVM (JUnit 4.13.2) | 28 tests pass: the same codec cases and golden bytes as Swift, AUCR round-trip / bounds / cyclic cause / torn record, exit-info dedup (match, pid reuse, process mismatch, run lifetime, ambiguous, non-crash reasons), run join, and the handler's delegation contract (delegates when capture throws, reentrancy, previous handler's failure propagates) |
| `kotlinc` compile of **all** `android/src/main` Kotlin against the real `android.jar` (API 35) + `androidx.annotation`, with a typecheck-only stub of the Expo Kotlin API | compiles. The Android framework calls are real; the Expo DSL calls are checked against transcribed signatures only. |
| `tsc --noEmit` on `src/` | passes |
| `node --test plugin/__tests__/plugin.test.js` (pure plugin helpers) | 4 tests pass. `withInfoPlist` / `withAndroidManifest` wiring itself was not executed. |

Not verified at all: CocoaPods resolution of `KSCrash/Recording` next to `ExpoModulesCore`; the pod `test_spec`
(its `-module-alias` flag is untested); Gradle/AGP build and R8; iOS-specific KSCrash behaviour (the macOS run
exercises the same sources but not iOS signal/Mach delivery, app lifecycle, file protection or the debugger
interplay); every Android runtime behaviour beyond the JVM (real process death, `ApplicationExitInfo` contents and
timing, `traceInputStream`, meta-data parsing); the Expo JS ↔ native argument/return conversion of this module.

## Device verification still required

- [ ] **Pre-JS crash** (iOS + Android): crash in native code before the JS bundle loads; relaunch; the report is
      drained with the crashed run's `process_run_id`, the build's `artifact_set_id`, empty session/operation, and
      `installed_before_js: true` in health.
- [ ] **Normal crash after JS**: iOS report symbolicates against the exact dSYM; Android record retraces with the
      exact R8 `mapping.txt`; cause chain and line numbers intact.
- [ ] **Torn snapshot**: kill the process / cut power during a burst of `persistContext`; next launch recovers the
      last valid revision or reports unknown, never a mixed record. Measure real power-loss durability separately.
- [ ] **Crash before persist**: update context non-critically and crash inside the debounce window → previous
      revision + `uncertain: true`.
- [ ] **Logout**: `resetIdentity()`, new login, then drain an older run's report → old run's subject (or none),
      never the new user; `identity_epoch` advanced.
- [ ] **Offline restart**: crash, relaunch several times without network → same `event_id`s every time, nothing
      deleted, stores stay within quota.
- [ ] **ACK loss**: server commits, client never sees the response → resend yields `duplicate`, single occurrence;
      report deleted only after that ACK.
- [ ] **Android handler + exit-info, same crash** → one `crash` + one `duplicate` with
      `matched_uncaught_event_id`; measure the real handler-to-exit-record time gap on several vendors and tune
      the `[-2 s, +10 s]` window.
- [ ] **Android native crash** on API 31+ (tombstone present → `android_tombstone_pb` crash + exit-info
      duplicate), API 30 (exit-info only), API < 30 (nothing; documented).
- [ ] **OS kill / force-stop / swipe-away / low-memory kill / ANR** on both platforms → no `crash` disposition.
- [ ] **Termination behaviour**: with the module installed, an uncaught Java exception still shows the system
      crash dialog / kills the process exactly as without it; thread-specific handler bypass observed.
- [ ] Multi-process Android app: each process gets its own run; reports of a secondary process drain correctly.
- [ ] Startup cost on the main thread (iOS KSCrash install; Android manifest read + file open), disk write counts.
- [ ] App upgrade and module removal: old run directories and the KSCrash store are pruned / harmless.
- [ ] Expo Go / web: `isAvailable() === false`, calls reject with `ERR_ARGUS_NATIVE_UNAVAILABLE`, nothing throws at
      import time.
- [ ] 16 KB page-size device: app with the module installs and starts (expected trivially; no native libs).

## Development

```sh
pnpm --filter @getargus/expo typecheck
pnpm --filter @getargus/expo test        # config-plugin helpers (node:test, no dependencies)
```

`package.json` points `main` / `types` at `src/index.ts` so workspace consumers and Metro need no build step;
`publishConfig` switches them to `build/` for the published package (`pnpm build` first). `src/expo-shim.d.ts`
declares the single `expo` export used here so `tsc` does not depend on the Expo package being resolvable.
`expo` and `react-native` are peer dependencies marked optional in `peerDependenciesMeta` purely so that a
workspace install is not forced to pull them in; the module is useless without both. The podspec sits at the
package root, so `expo-module.config.json` names it through `apple.podspecPath` (autolinking only auto-discovers
podspecs one directory down).

Native unit tests:

- **Swift** — `ios/Tests` import the module as `ArgusObservabilityCore`. Fastest loop is a SwiftPM package on
  macOS whose target path is `ios/Core` and whose test target path is `ios/Tests`
  (`platforms: [.macOS(.v13)]`), then `swift test`. `ios/Core` deliberately imports only Foundation/CryptoKit.
- Both suites include the pure performance logic (`ios/Core/PerfCore.swift`, `core/PerfCore.kt`: hang accounting,
  the run-loop gap / looper lag rule, the launch timeline). The UIKit / Android glue around it
  (`ios/ArgusPerformance.swift`, `ArgusPerformance.kt`) is verified by running the example app, not by unit tests.
- **Kotlin** — `android/src/test` are plain JUnit 4 tests with no Android or Robolectric dependency
  (`./gradlew :getargus-expo:testDebugUnitTest` inside an app, or `kotlinc` + JUnit directly).
