---
packages: [expo]
type: feature
wire: false
commits: []
---
The config plugin option `uploadSymbols` (default `true`; `'required'`; `false`) makes every Release build upload its
own symbols. iOS: "Bundle React Native code and images" exports `SOURCEMAP_FILE` (the Hermes-composed map is written),
and a last run-script phase "Argus: build identity and symbols" gives the build a new artifact set id in the built
Info.plist and uploads the dSYMs, `main.jsbundle` and its map (`argus-build xcode`). Android: `app/build.gradle`
applies `@getargus/expo/android/argus.gradle`, which merges a per-build id into the manifest (placeholder
`${argusArtifactSetId}`) and runs `argusUpload<Variant>` before `assemble<Variant>` / `bundle<Variant>` of every
non-debuggable variant (R8 mapping, Hermes map + bundle, native libraries with DWARF or a symbol table). Works for
`expo run:* ` Release builds, plain `xcodebuild` / `gradlew`, CI and EAS Build. Credentials only from the build
environment (`ARGUS_URL`, `ARGUS_UPLOAD_KEY`); missing ones give one warning, `uploadSymbols: 'required'` or
`ARGUS_SYMBOL_UPLOAD=required` fails the build instead, `ARGUS_SYMBOL_UPLOAD=off` skips the step.

Upgrade: run `expo prebuild` again (the phase and the Gradle apply are written by the plugin) and keep
`@getargus/build-tools` installed (the build steps run it). Set `ARGUS_URL` and `ARGUS_UPLOAD_KEY` where the native
build runs (EAS: environment variables of the build profile's environment, the key with secret visibility). An
`ARGUS_ARTIFACT_SET_ID_IOS` / `_ANDROID` given at prebuild time is still used, but an id belongs to one build: unset
it and the build generates one per build. On Android the manifest now carries the placeholder; the id given at
prebuild time moves to `gradle.properties` (`argus.artifactSetId`). `uploadSymbols: false` restores the previous
behaviour exactly. Kotlin `build.gradle.kts` app scripts get a warning and must apply `argus.gradle` themselves.
