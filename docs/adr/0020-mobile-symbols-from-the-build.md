# ADR 0020 — Mobile symbols are uploaded by the build itself; every unresolved frame says why

Status: accepted · 2026-11-14 · Builds on `docs/protocol/artifacts-v1.md`, ADR 0003 (symbolication libraries), ADR 0009 (mobile core)
Code: `packages/build-tools/src/mobile.ts`, `native-ids.ts`, `http-upload.ts`; `packages/expo-observability/plugin/index.js`,
`android/argus.gradle`, `scripts/build-hook.js`; `crates/server/src/symbolication_report.rs`,
`crates/storage-postgres/src/artifacts.rs` (`reuse_verified_native`, `native_files_*`, `event_waits`), `crates/worker/src/process.rs`
(`platform_mismatch`), `crates/storage-postgres/src/errors.rs` (`enqueue_reprocess_for_keys`)
Proof: `packages/build-tools/test/mobile.test.ts`, `mobile-discover.test.ts`, `crates/e2e/tests/symbolication.rs`, the real runs in
`docs/evidence/g7-mobile-symbols-2026-11-14/` (VERIFICATION key G7-SYMBOLS)

## The question

A consumer removing Sentry (SNK, 2026-11-13) found that nothing in its build uploads Argus symbols: Sentry's Expo
plugin did that (Xcode phase, Gradle hook) and goes with it. Argus offered the pieces — `withArgus` for Metro, the
config plugin writing an artifact set id into Info.plist / AndroidManifest at prebuild time, `argus-build upload ios |
android | expo-export` — but every step was manual: generate an id in the shell, keep it in the environment across
prebuild, build and upload, set `SOURCEMAP_FILE` by hand for iOS, run the upload after the build, and install the Rust
`argus` binary on the build machine for dSYM / mapping / `.so` (the Node uploader handled JavaScript only). EAS Build
machines have none of that.

## Decision

1. **The native build is the place.** The `@getargus/expo` config plugin (option `uploadSymbols`, default on) adds:
   * iOS: `SOURCEMAP_FILE` to "Bundle React Native code and images" (so the Hermes-composed map is written), and a last
     run-script phase "Argus: build identity and symbols" (`argus-build xcode`). It gives a Release build a **new**
     artifact set id unless one is given (`ARGUS_ARTIFACT_SET_ID_IOS` / `_ID`, or one baked by the app config, read from
     the *source* Info.plist so an incremental build does not reuse the previous build's id), writes it into the
     **built** Info.plist (before code signing), and uploads the app's dSYM (plus framework dSYMs in the same folder),
     `main.jsbundle` and its map. Debug builds do nothing.
   * Android: `apply from: …/@getargus/expo/android/argus.gradle`. For every non-debuggable variant a task writes a new
     id that is merged into the manifest through the placeholder `${argusArtifactSetId}`, and `argusUpload<Variant>`
     (before `assemble<Variant>` / `bundle<Variant>`) uploads `mapping.txt`, the Hermes-composed map + bundle and the
     merged native libraries that carry DWARF or a symbol table (`ARGUS_NATIVE_LIBS=all|debug|none`).
   This one mechanism serves `expo run:* --configuration/--variant release`, plain `xcodebuild` / `gradlew`, CI and EAS
   Build, because EAS runs the same Xcode and Gradle builds with the build environment's variables.
2. **The embedded bundle carries no id of its own.** `@getargus/react-native` already falls back to the native id when
   the running bundle is the embedded one, and refuses the fallback for an OTA bundle (`missing_ota`). So the id
   exists in one place per build (the native config) and cannot disagree with what was uploaded. An OTA launch needs
   updates enabled, a non-embedded launch and an update id (2026-11-15: expo-updates installed without an updates URL
   reports `isEnabled: false` and `isEmbeddedLaunch: false` while the embedded bundle runs; 0.8.0 took that for OTA
   and sent no id, so the first real Android store build's symbols were never used; health `updates_launch`).
3. **Identity for native files stays the bytes'.** dSYM UUID, ELF GNU build id and the R8 mapping's set are what the
   server matches; the uploader reads Mach-O `LC_UUID` in Node, declares it, and the server verifies it (artifacts-v1).
   ELF ids are left to the server (it decides which objects are usable).
4. **Node uploads native files.** `http-upload.ts` sends dSYM / ELF / mapping (streamed above 32 MB); the Rust CLI is
   used only when `ARGUS_BIN` names it.
5. **EAS: confirm after the build.** `eas-build-on-success` (an npm lifecycle hook EAS runs in the project directory
   after a successful build; docs.expo.dev/build-reference/npm-hooks, read 2026-11-14) runs `argus-build
   eas-build-hook`: it reads the record the build step wrote (`.argus/builds/<platform>.json`), confirms the set is
   `ready` on the server and uploads again from the build output when the step was skipped or failed. EAS hooks do not
   run for custom builds (same page); those call the command as a step.
6. **OTA: one command.** `argus-build eas-update -- <eas update args>` generates one id per platform, runs `expo export
   --dump-sourcemap` with them, publishes exactly those bytes (`eas update --skip-bundler --input-dir`), and uploads the
   maps under the update ids EAS returned. `--no-publish` does the same for self-hosted updates. EAS's own variables
   marked secret are not available to `eas update` (docs.expo.dev/eas/environment-variables/usage), so the upload key
   comes from the shell or CI there.
7. **Policy.** Credentials only from the build environment (`ARGUS_URL`, `ARGUS_UPLOAD_KEY`); nothing is written into
   the app or the native projects. `ARGUS_SYMBOL_UPLOAD=auto` (default): one warning when they are missing, a warning and
   a `failed` record when the upload fails, the build continues. `required` (or `uploadSymbols: 'required'`) fails the
   build in both cases (for OTA: nothing is published). `off` does nothing.
8. **Every unresolved frame has a reason.** `GET …/events/{id}/symbolication` (and `…/issues/{id}/symbolication`, MCP
   `get_symbolication_report`, `argus-build verify --event | --issue`) recomputes the resolver's requests with the
   worker's own `normalize` + `plan`, and for each identity reports what the worker found when it processed the event,
   what the store holds now, near misses (the same binary uploaded for other builds, the maps a set does have), a
   reason (`not_uploaded`, `wrong_id`, `wrong_platform`, `not_ready`, `file_not_in_set`, `no_mapping`, `corrupt`,
   `too_large`, `timed_out`, `unsupported`, `blob_missing`, `no_artifact_set_id`) and the fix.
9. **Two resolver rules made explicit.** A set of the other mobile platform is refused (`invalid_artifact`,
   `wrong_platform`): one id shared by iOS and Android would otherwise map an iOS stack through an Android map.
   Re-resolution on finalize queues at most one job per waiting event (a repeated finalize adds none). Those jobs
   are ordinary `process_event` jobs of an `error` / `crash`, so they run in the symbolication lane under its slots
   and time limit (ADR 0019); no job kind was added.
10. **Verified native bytes are reused.** A dSYM / ELF / mapping whose sha256 the project already stored and verified as
   the same kind is `uploaded` at manifest time with the ids found in it then (not when the new manifest declares an id
   the earlier verification did not find). An unchanged 140 MB `libreactnative.so` is sent once, not per build.
   *Amended 2026-12-29:* finding the stored copies is one index lookup per file of the new build (`artifacts_reuse`,
   migration 0037). It was a pass over every file the project ever stored, so `POST /v1/artifact-sets` got slower with
   each build; `artifact_quota.rs` counts the rows read against a history of 200 builds.

## Rejected

* **Id at prebuild time** (what the plugin did): one id per `expo prebuild`, so the second Release build from the same
  native project reuses it and its upload is refused (`409 manifest_conflict`), or worse, nobody uploads again.
* **Upload only from the EAS hook**: covers EAS, not local or CI builds, and the hook runs after the artifacts left the
  build's own context; the hook is kept as confirmation and retry.
* **Nearest-build matching** when an exact artifact is missing: wrong lines are worse than none (artifacts-v1 §1).

## Limits (2026-11-14)

* No real EAS cloud build or real `eas update` ran with these hooks (no account access): the hook was run the way EAS
  runs it, against local Release outputs (G7-SYMBOLS).
* Android: the placeholder id is produced by a task, so the configuration cache is not required to be off, but this was
  only run without it. Kotlin build scripts (`build.gradle.kts`) get a warning and no automatic apply.
* The OTA set's parent (needed for R8 frames of a native crash during an OTA) is not discovered: pass
  `--android-parent-set-id` or the report says `no_mapping` with that fix.
* Upload-time validation runs in the server's existing time-limited child process (`artifact_check_timeout_secs`;
  `e2e symbolication::a_hanging_or_dying_artifact_validation_is_isolated_and_reported`); worker-side parsing of a large
  artifact relies on the symbolication lane's time limit (ADR 0019). Neither has a memory limit (a killed validator is a
  failed validation and the server survives, but the machine's memory is shared).
