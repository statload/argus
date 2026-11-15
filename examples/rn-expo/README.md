# rn-expo

A generic Expo app wired to Argus: `@getargus/react-native` (JS capture, SQLite queue, network /
navigation / lifecycle), `@getargus/expo` (native crash capture) and `@getargus/build-tools`
(artifact set id in the bundle, artifact upload). It exists to run the P0-B crash matrix on a real
device.

> **Status.** iOS: built in Release (Hermes bytecode) and run on the **iOS 26.4 simulator**; the scripted
> crash matrix passes (`scripts/ios-crash-matrix.sh`, see "Automated run"). Android: built in Release with R8
> and run on an **API 34 emulator**; `scripts/android-crash-matrix.sh` passes, including a line-for-line
> comparison with Google's `retrace`; it also passed on an Android 10 / API 29 emulator and on a physical
> General Mobile G510 (Android 12 / API 31, commit `b8cad8e`). iOS has not run on a physical device.
> The app is excluded from the pnpm workspace; `scripts/ios-setup-example.sh` installs it against the
> SDK packages of this checkout.

Expo Go does not work: native crash capture needs a development or release build.

## Files

| File | Purpose |
|---|---|
| `index.ts` | imports `src/argus.ts` **before** the app, so the error hooks exist first |
| `src/argus.ts` | `init({ dsn, release, app, updates, beforeSend })` |
| `metro.config.js` | `withArgus(getDefaultConfig(__dirname))` — compiles the artifact set id into the bundle |
| `app.json` | `@getargus/expo` config plugin (native build identity), `expo-sqlite`, `expo-updates`, R8 enabled for Android release |
| `App.tsx` | one button per row of the crash matrix; a second screen and the performance buttons; the root in `<ArgusTouchBoundary>` and an "Offer" screen for user interactions (fields, an `ArgusIgnore`d one, a row with a person's name, a Send button that throws, the cost measurement) — run in `docs/evidence/rn-interactions-2026-11-15/`. On React Native 0.86.3 that throw (as row 1 below) was **fatal** in a Release build (`fatal: true`, the root unmounted; the event arrived with the next launch) |
| `src/navigation.tsx` | React Navigation container ref + `createNavigationTracker` (route names, screen transitions), with a minimal JS-only stack navigator |
| `modules/crash-lab` | local Expo module: native iOS crash, Android Java crash, "crash before JS on next launch", "block the main thread" |

## 0. Prerequisites

* A running Argus server and three keys from `argus bootstrap`: the DSN (ingest key), an upload key, a read key.
* The `argus` binary on `PATH` (or `ARGUS_BIN=/path/to/argus`).
* Xcode / Android Studio toolchains. A physical device is strongly preferred: a debugger attached
  to the process (Xcode "Run", `expo run:ios` without `--no-install` detaching, Android Studio)
  intercepts crashes before the in-app crash handler sees them.

```sh
# Outside this monorepo: copy the directory and install.
cp -R examples/rn-expo ~/argus-rn-example && cd ~/argus-rn-example
npm install            # until the @getargus packages are published: `npm pack` them in the monorepo
                       # (packages/sdk-core, sdk-react-native, expo-observability, build-tools) and install the tarballs
npx expo install --fix # align Expo package versions with the installed SDK

export EXPO_PUBLIC_ARGUS_DSN='https://<ingest key>@<argus host>'
export ARGUS_URL='https://<argus host>'
export ARGUS_UPLOAD_KEY='<upload key>'       # CI secret; never in the app
```

## 1. Development build (quick loop, not the acceptance run)

```sh
npx expo prebuild --clean
npx expo run:ios --device        # or: npx expo run:android --device
```

JS errors, rejections, network and navigation events work here. Stack traces are unminified and
there is no artifact set (the health line shows `artifact_set=missing`), so nothing about
symbolication is proven by a development build. In development React Native also shows its own
red box / LogBox — that is the framework behaviour Argus deliberately leaves in place.

## 2. Release build with an exact artifact set

One artifact set per platform build. Generate the id **before** building and keep it in the
environment for prebuild, the native build and the upload: the config plugin writes it into
`Info.plist` / `AndroidManifest.xml` (so a crash before JS has it) and `metro.config.js` compiles
the same id into the embedded bundle.

### iOS

```sh
export ARGUS_ARTIFACT_SET_ID_IOS=$(npx argus-build new-id --prefix ios-1.0.0-1)
npx expo prebuild --clean --platform ios

# Ask React Native's bundle build phase for the Hermes-composed source map.
echo "export SOURCEMAP_FILE=\"$PWD/ios/build/main.jsbundle.map\"" >> ios/.xcode.env.local

npx expo run:ios --configuration Release --device

# What will be uploaded (no network): every .dSYM + main.jsbundle.map
npx argus-build collect ios --set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --dir ios/build
npx argus-build upload  ios --set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --dir ios/build \
  --release 'argus-rn-example@1.0.0+1' --native-release 1.0.0 --native-build 1
```

### Android

```sh
export ARGUS_ARTIFACT_SET_ID_ANDROID=$(npx argus-build new-id --prefix android-1.0.0-1)
npx expo prebuild --clean --platform android
npx expo run:android --variant release --device

# mapping.txt (R8) + index.android.bundle.map (written by the React Native Gradle plugin)
npx argus-build collect android --set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID" --dir android/app/build
npx argus-build upload  android --set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID" --dir android/app/build \
  --release 'argus-rn-example@1.0.0+1' --native-release 1.0.0 --native-build 1
```

`collect` prints warnings when a piece is missing (no dSYM, no `mapping.txt`, no JS map). Do not
start the matrix until `argus artifacts status <set id>` says `ready`.

With EAS Build the steps are the same: set the two variables in the build profile's `env`, and run
the `argus-build upload …` commands from an `eas-build-on-success` hook, pointing `--dir` at the
directories that actually contain the artifacts in that hook (check with `collect` first).

## 3. The crash matrix

Disconnect the debugger (launch the app from the home screen). After each crash, **open the app
again**: native reports are sent by the next launch, and only removed from the device after the
server acknowledged them. "Flush + health" shows `pending_reports` and the queue.

| # | Case | How | Expected in Argus |
|---|---|---|---|
| 1 | JS error | "JS error (uncaught, in an event handler)" | one `error` event, `mechanism: errorutils`, `fatal: false`; frames resolve to `App.tsx` through the uploaded map. The app keeps running. |
| 1b | Fatal JS error | "JS fatal error (thrown from a timer)" | release build: the app terminates (framework behaviour, unchanged). One `error` event with `fatal: true` if it reached the SQLite queue before the process died — sent on the next launch. On iOS the termination itself is additionally seen by native capture as a crash report (`RCTFatal`); expect both and check they are not counted as two unrelated issues. |
| 2 | Unhandled rejection | "Unhandled promise rejection" | one `error` event, `mechanism: unhandledrejection`. Health shows `rejections=hermes`; if it shows `unavailable`, this runtime exposes no tracker and the case is **not covered**. |
| 2b | Late handled | "Rejection handled late" | the `error` event, then a `argus.rejection_handled` domain event with the same `capture_id` after ~1.5 s; no second error. |
| 3 | Render error | "Render error (error boundary)" | one `error` event, `mechanism: error_boundary`, with a component stack; no duplicate from the global handler. |
| 4 | Native iOS crash | "Native iOS crash", relaunch | one `crash` event (`report.format: kscrash_json`) whose `process_run_id` / `session_id` are those of the **crashed** run; `CrashLab.crashNow` resolves through the dSYM. |
| 5 | Android Java crash | "Android Java crash", relaunch | one crash occurrence with class/method/line retraced through `mapping.txt` and the `IllegalStateException` cause; the system crash dialog / process death is unchanged. On API 30+ the matching `ApplicationExitInfo` record arrives too and must not become a second occurrence. |
| 6 | Pre-JS crash | "Arm pre-JS crash for the next launch", close the app, open it (it dies during start), open it again | one crash with the build's `artifact_set_id`, **no** session / operation, and health `before_js=true`. |
| 7 | Crash inside an operation | "Critical operation, then crash inside it", then 4 or 5 | the crash carries that `operation_id` and `crash_context.uncertain: false`. |
| 8 | Logout | `identify('user-1')`, crash (4/5), relaunch, `reset()`, `identify` another user, flush | the crash keeps `user-1`; nothing of the new user is attached to it. |
| 9 | Offline restart | airplane mode, crash, relaunch twice, then go online | the same `event_id` each time; one occurrence; `pending_reports` drops to 0 only after delivery. |
| 10 | ACK loss | block the response (proxy that drops ingest responses), crash, relaunch, unblock, relaunch | server answers `duplicate` on the resend; one occurrence; the report leaves the device only then. |

For every row check the event in Argus **and** its symbolication status separately: an accepted
event (ACK) only proves durable receipt.

## Automated run: the crash matrix (G6)

The scenarios and the expected result of every cell are data: `scripts/crash-matrix/matrix.json` (scenarios ×
configurations; ADR 0023). `scripts/crash-matrix/run.py` drives the app, runs its own network proxy (online,
offline, ACK dropped after commit, response held while the app is killed, every second upload reset) and checks
what Argus stored; `scripts/ios-crash-matrix.sh` / `scripts/android-crash-matrix.sh` are its entry points.

```sh
scripts/ios-setup-example.sh                     # pack local SDKs, npm install
export EXPO_PUBLIC_ARGUS_DSN=… ARGUS_URL=… ARGUS_UPLOAD_KEY=… ARGUS_API_KEY=<read key> ARGUS_PROJECT=… ARGUS_DATABASE_URL=…
SIM_UDID=<your simulator> scripts/ios-build-example.sh   # Release build; the build uploads its own symbols (ADR 0020)
SIM_UDID=<your simulator> scripts/ios-crash-matrix.sh    # every cell of the installed build (Rust core off / on)
scripts/ios-crash-matrix.sh --plan                       # what would run, and which cells are "not supported" and why
```

The DSN's port is the proxy's (the driver listens there and forwards to `ARGUS_URL`). One Release build serves
several configurations: the app reads `ARGUS_CONFIG` (launch environment on iOS, intent extra on Android) before
`init` — `storage=sqlite|mmkv`, `hook=1|0|drop` (the `beforeSend` of `src/argus.ts`), `consent=granted|withheld`,
`fault=full` (a deterministic "disk full" of the JS queue: SQLite `max_page_count` / an MMKV instance that throws),
`env=…`. Only the Rust core needs its own build (`ARGUS_RUST_CORE=1`). Each configuration reinstalls the app.
Scenarios are `ARGUS_SCENARIO` values handled in `App.tsx` (`handled`, `rejection`, `render`, `js_fatal`, `native`,
`prejs_arm`, `op_native`, `logout_identify`, `logout_crash`, `identify_next`, `native_pii`, `consent_withdraw_crash`,
`native_then_corrupt`, `corrupt_queue`, `exit_clean`, `oom`, `anr`, `signal`, `native_lib`, `idle`, …). After each
scenario launch the app sends its SDK health as an `example.health` event, which the matrix reads.

Output: `.dev/crash-matrix/<platform>-<build>-<time>.json` (every cell: result, classification, identity, frame,
uploads seen by the proxy) and a `.md` table. A physical Android phone: `scripts/crash-matrix-device.sh android
<serial>` (both builds, one command).

**With the Rust mobile core** (`docs/adr/0009-mobile-rust-core.md`; off by default): build with `ARGUS_RUST_CORE=1`
(the config plugin's `rustCore`; a source checkout needs `scripts/mobile-core-build.sh` first) and run the same
matrix — it must give the same result. `EXPO_PUBLIC_ARGUS_BEFORE_SEND=0` leaves the example's `beforeSend` hook
out, which is when native code queues crash reports itself, before JavaScript starts. What only the core does is
checked by `scripts/mobile-core-device-check.sh ios|android` (build additionally with
`EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES=200000` and a DSN on the proxy port 8792): scenarios `native_pii` (a crash whose
message carries an e-mail address and a card number) and `flood` (far more telemetry than the queue holds).

OTA (two updates + rollback) is automated by `scripts/ota-test.sh android|ios`: it serves updates with
`scripts/ota-test-server.mjs` (a minimal expo-updates protocol server; `app.json` points `updates.url` at it),
shifts the lines of `App.tsx` before each export and asserts that every bundle's error resolves through its own
map.

The same scenario against the real EAS Update service: `eas login`, link the app (`eas init`), set in `app.json`
`updates.url` to `https://u.expo.dev/<projectId>` and `updates.requestHeaders` to `{"expo-channel-name": "main"}`,
`eas channel:create main`, rebuild, then `scripts/eas-ota-test.sh android`. It publishes the already exported
bundle (`eas update --skip-bundler`), so the bytes users get are the bytes whose map Argus has, and performs the
rollback with `eas update:republish`. The committed `app.json` keeps the local test server URL and no project id.

## Mobile vitals run

Scenario `vitals` (same launch mechanism as the crash matrix): cold start → 1.5 s on Home → navigate to Detail
(400 rows) → block the native main thread for 1000 ms (`CrashLab.blockMainThread`) → block the JS thread for 600 ms →
back to Home; then the app is sent to the background (Safari / HOME) and brought back. Stored events are read from
`GET /api/v1/projects/{project}/stats/mobile-vitals` and the timeline.

Two runs per platform, Release builds, iOS 26.4 simulator (iPhone 17e) and Android API 34 emulator on an
Apple-silicon Mac that was otherwise mostly idle (load average 5–8). Simulator numbers say that the measurement
works, not how fast a phone is.

| | iOS simulator | Android emulator |
|---|---|---|
| `cold_start` (process start → first route) | 1323, 903 ms | 1784, 1639 ms |
| … of which: launch hook / first native frame / `init()` at | 597 / 835 / 1233 ms and 364 / 598 / 852 ms | 496 / 946 / 1622 ms and 536 / 804 / 1537 ms |
| `js_boot` (`init()` → first route) | 90, 51 ms | 162, 102 ms |
| `transition` Home → Detail | 28, 26 ms | 93, 146 ms |
| `transition` Detail → Home | 4, 5 ms | 6, 4 ms |
| `hang` for the 1000 ms main-thread block | 1002, 1001 ms (count 1) | 951, 926 ms (count 1) |
| `js_stall` for the 600 ms JS block | 567, 548 ms | 581, 586 ms |
| `js_stall` during the main-thread block | none | 970, 939 ms (Android drives JS timers from the main thread) |
| `warm_start` (background → first frame) | 453, 449 ms | 24, 27 ms (`activity_recreated: false`) |
| one synchronous native call (`example.native_call_cost`, mean of 1000) | 19–22 µs | 15–19 µs |

Both under-reads are the documented ones: the Android looper sampler and the JS timer read up to 100 ms short, the
iOS run-loop observer is exact. The stall and hang of the Detail screen were charged to Detail, and its view ended
with `reported_on: "route_change"`; the last Home view ended with `"background"` and a `view_type: "resume"` view
followed the return.

Exclusion seen for real on Android: pressing HOME in the same `adb shell` command that starts the app produced
`app_start { start_type: "cold", excluded: "background_launch" }` with no value, followed by a `warm_start` of
159 ms (`activity_recreated: true`) when the app was opened. Earlier, with the emulator's keyguard up, a start was
reported as `excluded: "backgrounded"`.

On the Android emulator the first Home view regularly carries a real, unprovoked hang of 300–500 ms right after
the first screen (start-up work on the main thread); the iOS simulator shows none.

Same builds, `native` scenario followed by an `idle` launch with a background / foreground cycle: the crash arrived
on the next launch (`kscrash_json` on iOS; `argus_android_uncaught` plus its `android_exit_info` companion on
Android), each carrying the mark `src/argus.ts` sets in `beforeSend`, and `app.background` / `app.foreground` were
recorded. `init` is given neither `native`, `sqlite` nor an AppState: the bridge, the SQLite queue
(`Documents/SQLite/argus-spool.db` on the simulator) and AppState all come from Metro resolving the SDK's optional
packages — what `scripts/rn-metro-bundle-check.sh` asserts on the bundle.

Not exercised on a device or simulator (unit tests only): the MMKV queue, iOS pre-warming (`ActivePrewarm`), an iOS background
launch, a start backgrounded before the first screen on iOS (Safari could not be put in front fast enough through
`simctl`), a severe (≥ 2 s) hang, rotation, expo-router, and anything on a physical device.

## 4. OTA update (same release, different bundle)

An update gets its **own** artifact set, linked to the native build's set as its parent.

```sh
export ARGUS_ARTIFACT_SET_ID_IOS=$(npx argus-build new-id --prefix ios-1.0.0-1-ota)      # NEW ids:
export ARGUS_ARTIFACT_SET_ID_ANDROID=$(npx argus-build new-id --prefix android-1.0.0-1-ota)
npx expo export --dump-sourcemap                # bundles carry the OTA ids via metro.config.js

npx argus-build collect expo-export \
  --ios-set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --android-set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID"
npx argus-build upload expo-export \
  --ios-set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --android-set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID" \
  --ios-parent-set-id '<ios build set id>' --android-parent-set-id '<android build set id>' \
  --ios-update-id '<update id>' --android-update-id '<update id>' --runtime-version 1.0.0
```

Publish exactly the exported `dist/` (the bundle that carries these ids), then repeat rows 1 and 4:
JS frames must resolve with the **update's** map, native frames with the parent build's dSYM, and
health must show `artifact_set=bundle`. Roll back and check that old events still resolve with the
old set.

## What this example does not prove by itself

See "Verification status" in `packages/sdk-react-native/README.md` and
`packages/build-tools/README.md`: everything about Metro, Hermes, expo-updates and the native
module is unverified until this app has been built and the table above has been walked through
on devices.
