# rn-expo

A generic Expo app wired to Argus: `@argus-sdk/react-native` (JS capture, SQLite queue, network /
navigation / lifecycle), `@argus-sdk/expo` (native crash capture) and `@argus-sdk/build-tools`
(artifact set id in the bundle, artifact upload). It exists to run the P0-B crash matrix on a real
device.

> **Status.** iOS: built in Release (Hermes bytecode) and run on the **iOS 26.4 simulator**; the scripted
> crash matrix passes (`scripts/ios-crash-matrix.sh`, see "Automated run"). Android: built in Release with R8
> and run on an **API 34 emulator**; `scripts/android-crash-matrix.sh` passes, including a line-for-line
> comparison with Google's `retrace`. Neither platform has run on a physical device yet.
> The app is excluded from the pnpm workspace; `scripts/ios-setup-example.sh` installs it against the
> SDK packages of this checkout.

Expo Go does not work: native crash capture needs a development or release build.

## Files

| File | Purpose |
|---|---|
| `index.ts` | imports `src/argus.ts` **before** the app, so the error hooks exist first |
| `src/argus.ts` | `init({ dsn, release, app, updates })` |
| `metro.config.js` | `withArgus(getDefaultConfig(__dirname))` — compiles the artifact set id into the bundle |
| `app.json` | `@argus-sdk/expo` config plugin (native build identity), `expo-sqlite`, `expo-updates`, R8 enabled for Android release |
| `App.tsx` | one button per row of the crash matrix |
| `modules/crash-lab` | local Expo module: native iOS crash, Android Java crash, "crash before JS on next launch" |

## 0. Prerequisites

* A running Argus server and three keys from `argus bootstrap`: the DSN (ingest key), an upload key, a read key.
* The `argus` binary on `PATH` (or `ARGUS_BIN=/path/to/argus`).
* Xcode / Android Studio toolchains. A physical device is strongly preferred: a debugger attached
  to the process (Xcode "Run", `expo run:ios` without `--no-install` detaching, Android Studio)
  intercepts crashes before the in-app crash handler sees them.

```sh
# Outside this monorepo: copy the directory and install.
cp -R examples/rn-expo ~/argus-rn-example && cd ~/argus-rn-example
npm install            # until the @argus-sdk packages are published: `npm pack` them in the monorepo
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

## Automated run (iOS simulator)

```sh
scripts/ios-setup-example.sh                     # pack local SDKs, npm install
export EXPO_PUBLIC_ARGUS_DSN=… ARGUS_URL=… ARGUS_UPLOAD_KEY=… ARGUS_API_KEY=<read key> ARGUS_PROJECT=… ARGUS_BIN=…/argus
scripts/ios-build-example.sh                     # new artifact set id → prebuild → Release build → upload dSYMs + Hermes map → install
scripts/ios-crash-matrix.sh                      # runs the scenarios, relaunching after each crash, then asserts in Argus
```

The app reads the `ARGUS_SCENARIO` launch environment variable (`SIMCTL_CHILD_ARGUS_SCENARIO=native xcrun simctl launch …`)
and runs one row of the matrix through the same code as the buttons: `handled`, `rejection`, `render`, `js_fatal`,
`native`, `prejs_arm`, `op_native`, `logout_identify`, `idle`.

Android is the same with `scripts/android-build-example.sh` and `scripts/android-crash-matrix.sh`
(`JAVA_HOME` = JDK 17, `ANDROID_HOME`, a device or emulator on `adb`; scenarios are passed as an intent extra:
`adb shell am start -n dev.argus.example.rn/.MainActivity --es ARGUS_SCENARIO native`). Extra scenario: `signal`
(SIGSEGV → OS tombstone on API 31+). `app.json` enables cleartext HTTP so a local Argus is reachable; remove
`usesCleartextTraffic` for anything that is not a test build.

OTA (two updates + rollback) is automated by `scripts/ota-test.sh android|ios`: it serves updates with
`scripts/ota-test-server.mjs` (a minimal expo-updates protocol server; `app.json` points `updates.url` at it),
shifts the lines of `App.tsx` before each export and asserts that every bundle's error resolves through its own
map.

The same scenario against the real EAS Update service: `eas login`, link the app (`eas init`), set in `app.json`
`updates.url` to `https://u.expo.dev/<projectId>` and `updates.requestHeaders` to `{"expo-channel-name": "main"}`,
`eas channel:create main`, rebuild, then `scripts/eas-ota-test.sh android`. It publishes the already exported
bundle (`eas update --skip-bundler`), so the bytes users get are the bytes whose map Argus has, and performs the
rollback with `eas update:republish`. The committed `app.json` keeps the local test server URL and no project id.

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
