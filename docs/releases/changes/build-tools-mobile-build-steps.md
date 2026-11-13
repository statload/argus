---
packages: [build-tools]
type: feature
wire: false
commits: []
---
Mobile build steps and the symbol diagnosis: `argus-build xcode` and `argus-build gradle` (run by the `@getargus/expo`
build phase / Gradle task: per-build artifact set id, upload of the build's own dSYM / R8 mapping / `.so` / Hermes
map, a record in `.argus/builds/<platform>.json`), `argus-build eas-build-hook` (for `eas-build-on-success`: confirms
the set is ready on the server, uploads again when the build step was skipped or failed), `argus-build retry-upload
--platform ios|android`, `argus-build eas-update [--platform] [--dir] [--no-publish] -- <eas update args>` (export
with fresh ids, publish exactly those bytes with `eas update --skip-bundler`, upload the maps under the update ids),
and `argus-build verify --event <id> | --issue <id>` (per identity looked up: found, or the reason and the fix).
`ARGUS_SYMBOL_UPLOAD` = `auto` (default) | `required` | `off`; `ARGUS_NATIVE_LIBS` = `debug` (default) | `all` | `none`.
`setup --preset expo-router` adds the `eas-build-on-success` and `argus:update` scripts instead of `argus:upload`;
`discover` reports whether Release builds upload their symbols.

Upgrade: nothing is required. Apps set up with `argus:upload` keep working; `npx argus-build setup --preset
expo-router` adds the new scripts.
