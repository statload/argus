# @argus-sdk/build-tools

Argus' own build integration — it replaces vendor Metro / Next wrappers. Node only, no
dependencies. Three jobs:

1. **Identity**: generate an artifact set id at build start (`artifacts-v1.md` §1).
2. **Injection**: get that id into the bundle as *source* that goes through the bundler, so the
   bundle and its source map stay consistent. Built output, `.map` files and Hermes bytecode are
   never patched.
3. **Upload**: find the artifacts a build produced, decide which artifact set each belongs to,
   and call the Rust CLI (`argus artifacts upload`) with the right flags.

> **Status.** Argument construction, file discovery and the config helpers are unit-tested on
> fixture trees, and the generated arguments were accepted by the real `argus` binary in
> `--dry-run`. The Next.js path (webpack build, browser + server sets) has been run for real end to end by
> `scripts/p1-real-e2e.sh`. No real Metro, EAS, Xcode or Gradle build has been run through it. See
> [Verification status](#verification-status).

## Programmatic API

```ts
import {
  newArtifactSetId, isValidArtifactSetId, resolveArtifactSetId,
  artifactSetPrelude, writeArtifactSetModule /* alias: injectArtifactSetId */,
  planNext, planExpoExport, planNative, planFiles, uploadArgs, formatCommand, runUploads,
} from '@argus-sdk/build-tools';
import { withArgus } from '@argus-sdk/build-tools/metro';   // Metro config helper
import { withArgus } from '@argus-sdk/build-tools/next';    // Next.js config helper
```

* `newArtifactSetId(prefix)` → `<prefix>-<uuidv7 hex>`, same format as `argus artifacts new-id`.
* `resolveArtifactSetId(option, platform, env)` — `ARGUS_ARTIFACT_SET_ID_<PLATFORM>` →
  `ARGUS_ARTIFACT_SET_ID` → option. Environment wins so CI can inject the id; the
  `@argus-sdk/expo` config plugin follows the same rule for the native side.
* `writeArtifactSetModule({ file, artifactSetId })` writes a generated source file defining
  `globalThis.__ARGUS_ARTIFACT_SET_ID__`. It is idempotent and refuses to overwrite any file it
  did not generate.
* `plan*()` return `UploadPlan`s (one artifact set, one platform, explicit file list, warnings);
  `uploadArgs(plan)` turns one into CLI arguments; `runUploads(plans)` executes them in order and
  stops at the first failure.

### Metro (React Native / Expo)

```js
// metro.config.js
const { getDefaultConfig } = require('expo/metro-config');
const { withArgus } = require('@argus-sdk/build-tools/metro');
module.exports = withArgus(getDefaultConfig(__dirname), { /* artifactSetId: { ios, android } */ });
```

Writes `<projectRoot>/.argus/argus-artifact-set.<platform>.js` when the config is evaluated and
appends the matching file to `serializer.getPolyfills({ platform })`, after the existing
polyfills. A polyfill is part of the bundle Metro serialises and of the map it composes, and it
runs before any module — before Hermes compiles anything. Add `.argus/` to `.gitignore`.

An artifact set has one platform. A single-platform build (EAS build, `expo run:*`) can use
`ARGUS_ARTIFACT_SET_ID`; a process that bundles several platforms (`expo export`) needs
`ARGUS_ARTIFACT_SET_ID_IOS` and `ARGUS_ARTIFACT_SET_ID_ANDROID`. A platform without an id is
bundled unchanged and a warning is printed once.

### Next.js

```js
// next.config.mjs
import { withArgus } from '@argus-sdk/build-tools/next';
export default withArgus({ /* your config */ }, { /* artifactSetId, serverSourceMaps */ });
```

* Adds `env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID` (browser set) and
  `env.ARGUS_SERVER_ARTIFACT_SET_ID` (server set, default `<id>-node`). Next inlines `env` values
  at build time; no DefinePlugin and no post-processing. Pass them to the SDKs:
  `initClient({ artifactSetId: process.env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID })` in the browser,
  `init({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID })` on the server.
* Sets `productionBrowserSourceMaps: true` unless you set it yourself. That makes Next write
  `.next/static/**/*.js.map` — **and serve them**. Upload with `--delete-maps` (below) or remove
  them in your deploy step.
* Server source maps are not emitted by a default production build. `serverSourceMaps: true`
  wraps your `webpack` hook and sets `devtool: 'source-map'` for the production server
  compilation (webpack builds only; for Turbopack use the bundler's own setting). If you run Node
  with `--enable-source-maps`, stacks are already mapped and marked `premapped` by
  `@argus-sdk/node`; do not rely on both.

## CLI

```
argus-build new-id [--prefix <p>]
argus-build prelude --set-id <id> --out <file>
argus-build collect <target> [options]      # print the per-set file list and the argus commands; no network
argus-build upload  <target> [options]      # upload each set (--dry-run, --print, --transport)
```

The upload key is read from `ARGUS_UPLOAD_KEY`; it is never put on a command line. `ARGUS_URL`
selects the server.

**No binary needed for JavaScript.** Sets that contain only source maps and bundles (`next`,
`expo-export`, `files` with JS) are uploaded from Node over HTTP: manifest, missing blobs,
finalize. Re-running uploads nothing that is already there, and the command fails unless the set
ends up `ready`. Sets with native symbols (dSYM, ELF, R8 mapping) go through the `argus` binary,
which validates them with the server's own parser; `ARGUS_BIN` / `--argus-bin` selects it and
also forces it for JS sets. `--transport http|cli|auto` (env `ARGUS_UPLOAD_TRANSPORT`) overrides
the choice.

| Target | Artifact sets | Files | Naming (`--strip-prefix` / `--url-prefix`) |
|---|---|---|---|
| `next` | `next:browser` → `--set-id`, platform `web` | `.next/static/**/*.js` + `.js.map` (pairs only) | `/_next/static/chunks/app-123.js` (`.next` / `/_next/`; change with `--url-prefix` for a basePath) |
| | `next:server` → `--server-set-id` (default `<id>-node`), platform `node` | `.next/server/**/*.js` + `.js.map` | `.next/server/app/page.js` (project dir / none) |
| `expo-export` | one per platform: `--ios-set-id`, `--android-set-id`; `--ota`, `--update-id`, `--runtime-version`, `--parent-set-id` | the bundle named in `dist/metadata.json` + its `.map` | `entry-<hash>.hbc` (file name) |
| `ios` | `--set-id`, platform `ios` | every `*.dSYM` under `--dir` (passed as directories), `*.jsbundle.map` / `*.bundle.map` and the bundle next to it | `main.jsbundle` (file name) |
| `android` | `--set-id`, platform `android` | `mapping.txt`, `*.bundle.map`, the bundle (`--bundle`), `.so` with `--native-libs` | `index.android.bundle` (file name) |
| `files` | `--set-id`, `--platform` | `*.map` + generated file under `--dir` | as given |

Browser and server chunks of a Next build never share a set: same file names can exist in both,
and the server resolves a frame by artifact set + name. `next --delete-maps` removes the browser
`.map` files from `.next/static` after **all** uploads succeeded.

Update id for `expo-export`: taken from `--update-id` / `--ios-update-id` / `--android-update-id`,
else from `metadata.json` if it has `fileMetadata.<platform>.updateId|id` or a top-level
`updateId|id`. A stock `expo export` `metadata.json` is not known to contain one, so pass the id
your update server assigned; without it the plan still works (matching is by artifact set id) and
a warning is printed.

## Verification status

| Integration point | State |
|---|---|
| Id format, validation, env precedence | unit-tested |
| Generated prelude defines the global; generated file is idempotent; foreign files are never overwritten | unit-tested (evaluated in a `vm` context) |
| Metro `withArgus`: polyfill list composition per platform, chaining, missing id | unit-tested against a structural config. **Not run in Metro**: that Metro (as shipped with Expo SDK 57) transforms a file under `<projectRoot>/.argus/`, includes it in the bundle and its source map, that Expo's serializer honours `getPolyfills` on every platform, and that the global is readable from Hermes bytecode |
| Next `withArgus`: `env`, source map flag, webpack hook chaining, config functions | unit-tested against plain objects. **Not run in `next build`**: that both variables are inlined in client and server bundles, and that the server `devtool` override produces usable maps for app-router server chunks |
| File discovery and set separation for Next / Expo export / iOS / Android | unit-tested on fixture trees shaped like the documented outputs. **Real output layouts are not verified** (`.next` of the Next version in use, `expo export` of SDK 57, Xcode / Gradle / EAS artifact locations) |
| CLI arguments | unit-tested; additionally accepted by the real `argus artifacts upload --dry-run`, whose manifest showed the expected `platform`, `is_embedded`, `update_id`, `parent_artifact_set_id`, `name` and `bundle_name` for web, Next and Expo-export fixtures |
| dSYM / `mapping.txt` / `.so` handling by the Rust CLI | not exercised here (fixtures are placeholders, not real symbol files) |
| Whether the names produced here equal the file names in real runtime stack frames (OTA bundles loaded by expo-updates from its own storage path in particular) | **not verified**; if they differ, symbolication reports `missing_artifact` rather than a wrong line |
| A real upload followed by symbolication of a known frame | not done |
