# @getargus/build-tools

Argus' own build integration — it replaces vendor Metro / Next wrappers. Node only; runtime
dependencies: `@babel/parser` (MIT, parsing for discover / setup), `yaml` (ISC, workspace and
lockfile reading) and `@getargus/core` (the test event of `verify`). Four jobs:

0. **Setup**: `npx @getargus/build-tools init` detects Next.js / Node / Expo and writes the
   instrumentation files, the config wrapper and the env names ([Setup](#setup-argus-build-init)).
1. **Identity**: generate an artifact set id at build start (`artifacts-v1.md` §1).
2. **Injection**: get that id into the bundle as *source* that goes through the bundler, so the
   bundle and its source map stay consistent. Built output, `.map` files and Hermes bytecode are
   never patched.
3. **Upload**: find the artifacts a build produced, decide which artifact set each belongs to,
   and upload them — for Next.js at the end of `next build`, with no extra CI step.

> **Status.** The Next.js path is verified against real `next build` runs of Next 15.5 (webpack
> and Turbopack, also `output: 'standalone'`) with a local artifacts server: both sets uploaded
> once, browser maps gone afterwards. `init` was run in a fresh Next app that was then built for
> real. No real Metro, EAS, Xcode or Gradle build has been run through this package. See
> [Verification status](#verification-status).

## Discover, set up, verify: `argus-build discover | setup | verify`

```
npx argus-build discover [--dir <path>] [--app a,b] [--json]      # read-only, no network
npx argus-build setup --dir <app> [--preset next-trpc|node-bullmq|expo-router] --dry-run | --yes | --undo
      [--no-install] [--packages-from <dir of .tgz>] [--browser-dsn runtime|build] [--with-verify-route]
      [--entry <file>]… [--flow <procedure>]… [--json]
npx argus-build verify --dir <app> [--app-url <url>] [--browser <chrome>] [--expect "<title>@<file>:<line>"]…
      # DSN: --dsn / $ARGUS_DSN, read key: $ARGUS_API_KEY, project: --project / $ARGUS_PROJECT
npx argus-build verify --release <r> [--app-url <url>] [--browser <chrome>] [--platform web,node|ios|android] [--strict] [--json]
```

* **discover** finds the apps of a workspace (from `pnpm-workspace.yaml` / `workspaces`), their
  framework and library versions classified against the support matrix of `docs/VERIFICATION.md`
  (one data file, `src/setup/support-matrix.json`), entry points and whether Argus reaches each
  one (import graph from the entry, test files excluded), init calls and where their DSN / release
  come from, tRPC procedures, BullMQ queues / workers / schedulers, build config shape, artifact
  upload step, DSN wiring and public-prefixed secret keys. Flow suggestions are labelled guesses.
  Anything it cannot decide is listed under "could not determine".
* **setup** turns the gaps into edits (Babel AST, spliced at the node, formatting kept), shows them
  as a unified diff, writes only inside the app, installs with the detected package manager, journals
  every run in `.argus/setup/journal.json`; a second run changes nothing and `--undo` restores the
  files. Shapes it cannot parse are printed as manual steps, never edited.
* **verify** sends a labelled test error and checks arrival, release, the original source line
  (artifact matched) and the browser → backend trace; every failure names cause and fix. The checks
  are functions in `src/setup/verify.ts`.
* **verify --release** proves monitoring of exactly this release after a deploy or a build: a
  registered canary error from the app's real build (check route, check page in headless Chrome)
  must arrive, land in the canary issue and resolve to its source line; for iOS / Android, the
  recorded build's release, compiled-in DSN and one known frame resolved by the server through the
  uploaded symbols; then the server's monitoring state of the release. Exit 1 names what is missing
  (`src/setup/release-proof.ts`; CI and EAS examples in `docs/setup.md`).

Full description, presets and refusal rules: [`docs/setup.md`](../../docs/setup.md). Real runs:
`scripts/setup-real-e2e.sh` (Next + tRPC + BullMQ) and `scripts/setup-expo-e2e.sh` (Expo Router, up to
`expo export`). `init` below is the earlier, simpler command and still works.

## Setup: `argus-build init`

```
npx @getargus/build-tools init            # show what would be written (asks before writing on a terminal)
npx @getargus/build-tools init --yes      # write
npx @getargus/build-tools init --yes --dsn 'https://<ingest key>@<host>'
npx @getargus/build-tools init --dry-run  # never writes, whatever else is given
```

Reads `package.json` in the current directory (in a monorepo: run it inside the app's package;
`--dir <path>` points elsewhere) and prints every file it writes, in full.

| Project | Written | Printed for you to do |
|---|---|---|
| Next.js (app or pages router, `src/` or not, TS or JS) | `instrumentation.ts` (`register` + `onRequestError`), `instrumentation-client.ts`, `withArgus()` around the export of `next.config.*` (or a new `next.config.mjs`), the variable names in `.env.example` | install command, where to set the DSN and the upload variables |
| Node (ESM or CommonJS, TS or JS) | `argus.ts` / `.js` / `.mjs` / `.cjs` with `init()` (in `src/` when it exists), `ARGUS_DSN=` in `.env.example` | install command, the `import './argus.js'` line for the entry file |
| Expo / React Native | nothing | packages, the `app.json` plugin entry, the `metro.config.js` lines, the upload command |

What it will not do:

* **Overwrite a file.** An existing `instrumentation.*` or `argus.*` is left alone and the snippet
  to merge is printed. `next.config.*` is rewritten only when its export is a single
  `export default <identifier>` / `module.exports = <identifier>`; any other shape (an object
  literal, another wrapper, a function) gets the two-line diff printed instead.
* **Put a secret in a tracked file.** `.env.example` gets names without values. `--dsn` writes to
  `.env.local` (Next) or `.env` (Node) only if git ignores that file; otherwise the lines are
  printed.
* **Install anything.** The command for the detected package manager (`packageManager` field,
  else the nearest lockfile: pnpm, yarn, bun, npm) is printed.
* **Change anything on a second run.** Files that already use Argus are reported as `ok`.

Without `--yes` and without a terminal (CI, a pipe) it only prints the plan.

## Programmatic API

```ts
import {
  newArtifactSetId, isValidArtifactSetId, resolveArtifactSetId,
  artifactSetPrelude, writeArtifactSetModule /* alias: injectArtifactSetId */,
  planNext, planExpoExport, planNative, planFiles, uploadArgs, formatCommand, runUploads,
  uploadNextBuild,              // what withArgus runs at the end of `next build`
  planInit, applyInit, runInit, // `argus-build init` as functions
} from '@getargus/build-tools';
import { withArgus } from '@getargus/build-tools/metro';   // Metro config helper
import { withArgus } from '@getargus/build-tools/next';    // Next.js config helper
```

* `newArtifactSetId(prefix)` → `<prefix>-<uuidv7 hex>`, same format as `argus artifacts new-id`.
* `resolveArtifactSetId(option, platform, env)` — `ARGUS_ARTIFACT_SET_ID_<PLATFORM>` →
  `ARGUS_ARTIFACT_SET_ID` → option. Environment wins so CI can inject the id; the
  `@getargus/expo` config plugin follows the same rule for the native side.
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
const { withArgus } = require('@getargus/build-tools/metro');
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
import { withArgus } from '@getargus/build-tools/next';
export default withArgus({ /* your config */ }, { /* options */ });
```

With `ARGUS_URL` and `ARGUS_UPLOAD_KEY` in the environment of `next build`, that is all: the
build gets an artifact set id, compiles it in, uploads the browser and the server source maps to
their two sets and removes the browser maps from the output. Without those variables nothing is
uploaded and nothing is printed.

* **Id.** Adds `env.NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID` (browser set) and
  `env.ARGUS_SERVER_ARTIFACT_SET_ID` (server set, default `<id>-node`). Next inlines `env` values
  at build time; no DefinePlugin and no post-processing. The SDK entry points read them by
  themselves: `initClient()` from `@getargus/browser/next`, `register()` from
  `@getargus/node/next` and `@getargus/node/next-edge` (an explicit `artifactSetId` option wins;
  `argus-build init` still writes the explicit form, which is equivalent). Verified in real
  webpack and Turbopack builds with the packages installed from tarballs. One exception: with
  `@getargus/node` in `serverExternalPackages` Next does not compile the SDK, nothing is inlined
  into it and the build prints a warning — pass
  `register({ artifactSetId: process.env.ARGUS_SERVER_ARTIFACT_SET_ID })` in `instrumentation.ts`
  (app code is always compiled) or set that variable in the server's environment. The id comes from `ARGUS_ARTIFACT_SET_ID[_WEB]`, else the
  `artifactSetId` option; a build that uploads and has neither generates one
  (`next-<uuidv7>`) and keeps it in `ARGUS_ARTIFACT_SET_ID_WEB`, so Next's build workers compile
  in the same id the upload uses. Do not hard-code an id: a set is one build.
* **Upload** — `upload: 'auto' | true | false` (default `'auto'`: when both variables are set).
  It runs in Next's `compiler.runAfterProductionCompile` hook: once per `next build`, in the main
  process, after the server, edge and client compilers (webpack or Turbopack) have written their
  output, before type checking and static generation. `ARGUS_RELEASE` and `ARGUS_GIT_SHA` are
  put on the manifest. **Needs Next 15.4+**; on an older Next a warning says so once and you run
  `argus-build upload next --delete-maps` after the build.
* **A failed upload** — `onUploadError: 'warn' | 'fail'` (default `'warn'`): the reason is
  printed and the build continues, because a monitoring outage must not block a deploy. `'fail'`
  fails the build.
* **Commits** — `uploadCommits` (default: on for a build that uploads). After the source maps,
  the commits of this build are uploaded for the release (`release` option, else
  `ARGUS_RELEASE`; it also names the artifact sets): see [Commits](#commits-argus-build-commits).
  `commitIdentity: 'name' | 'none' | 'name+email'` (default `'name'`, env
  `ARGUS_COMMIT_IDENTITY`) and `commitPathPrefix`. Without a release name, or outside a git
  checkout (a Docker build context without `.git`), or against a server that predates commit
  uploads, nothing is sent and one line says why. A failed commit upload follows
  `onUploadError`.
* **Browser maps** — `productionBrowserSourceMaps` is set unless you set it yourself; Next then
  writes `.next/static/**/*.js.map` **and would serve them**. `deleteBrowserMapsAfterUpload`
  (default: true when `withArgus` turned the maps on, false when your config did) removes them
  when the upload step is over — also after a failed upload that only warned, since that build
  goes on to be deployed. With `onUploadError: 'fail'` they are left for a retry. **A build
  without upload credentials emits no browser maps**; when you upload in a separate step, pass
  `browserSourceMaps: true` and run `argus-build upload next --delete-maps` before deploying.
* **Server maps** — `serverSourceMaps` sets `devtool: 'source-map'` for the production server
  compilation (your `webpack` hook is chained). Default: on when the build uploads, off
  otherwise. Turbopack writes server maps on its own. If you run Node with
  `--enable-source-maps`, stacks are already mapped and marked `premapped` by `@getargus/node`;
  do not rely on both.
* **Names** — browser chunks are named `<urlPrefix>static/...`; `urlPrefix` defaults to
  `/_next/` below the path of `assetPrefix`, else `basePath`.

### Expo / React Native: the build uploads its own symbols

With the `@getargus/expo` config plugin (`uploadSymbols`, default on) a Release build uploads its dSYM / R8 mapping /
`.so` / Hermes map itself (`argus-build xcode` from an Xcode phase, `argus-build gradle` from a Gradle task) when
`ARGUS_URL` and `ARGUS_UPLOAD_KEY` are in the build environment; `ARGUS_SYMBOL_UPLOAD=required` fails builds whose
symbols cannot be uploaded. EAS: `"eas-build-on-success": "argus-build eas-build-hook"`. OTA:
`argus-build eas-update --platform all -- <eas update args>` (`--no-publish` for self-hosted updates). A failed or
skipped upload: `argus-build retry-upload --platform ios|android`. Diagnosis of one event:
`argus-build verify --event <id>`.

The manual commands remain, with `ARGUS_URL` and `ARGUS_UPLOAD_KEY` set (native symbols go over HTTP from Node; set
`ARGUS_BIN` to use the `argus` CLI instead):

```sh
# after `expo export` (OTA update); ids are the ones the bundles were built with
npx argus-build upload expo-export --ios-set-id "$ARGUS_ARTIFACT_SET_ID_IOS" --android-set-id "$ARGUS_ARTIFACT_SET_ID_ANDROID"

# after a native build
npx argus-build upload ios     --set-id "$ARGUS_ARTIFACT_SET_ID" --dir <xcarchive or dSYMs folder>
npx argus-build upload android --set-id "$ARGUS_ARTIFACT_SET_ID" --dir android/app/build
```



## CLI

```
argus-build init [--dsn <dsn>] [--yes] [--dry-run] [--dir <project>]   # see Setup
argus-build new-id [--prefix <p>]
argus-build prelude --set-id <id> --out <file>
argus-build collect <target> [options]      # print the per-set file list and the argus commands; no network
argus-build upload  <target> [options]      # upload each set (--dry-run, --print, --transport)
argus-build commits --release <r> [options] # upload this build's commits and CODEOWNERS (--dry-run prints them)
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

Turbopack names a browser chunk's map after the map's own hash (`21…80.js` →
`4b…ca.js.map`); such a map is paired with its chunk through the chunk's `sourceMappingURL`
comment and uploaded under the chunk's name. Only the HTTP transport can say that; the `argus`
binary names a map after its file, so do not force `ARGUS_BIN` for a Turbopack build.

Update id for `expo-export`: taken from `--update-id` / `--ios-update-id` / `--android-update-id`,
else from `metadata.json` if it has `fileMetadata.<platform>.updateId|id` or a top-level
`updateId|id`. A stock `expo export` `metadata.json` is not known to contain one, so pass the id
your update server assigned; without it the plan still works (matching is by artifact set id) and
a warning is printed.

## Commits: `argus-build commits`

Argus answers "which commits between the last good release and the failing one touched this
stack, and who owns that code" — without access to your repository. This command, run where the
checkout is, sends the facts for one release:

```bash
ARGUS_URL=https://argus.example.com ARGUS_UPLOAD_KEY=… argus-build commits --release web@1.0.1
```

| Sent per commit | |
|---|---|
| id, parent ids, committer time | always |
| subject (first line of the message) | always; the body only with `--include-body` |
| author | `--identity name` (default): display name · `none`: nothing · `name+email`: name and address |
| changed files | repository path, `added / modified / deleted / renamed` (+ old path) |
| changed line ranges | hunk positions (`@@ -a,b +c,d @@`), never the lines themselves |

Also sent: the `CODEOWNERS` file of the commit (`.github/`, the root, `docs/`, `.gitlab/` — the
first that exists), parsed into rules. **Never sent:** file contents, diff bodies, the
committer, branch names, remote URLs. Author names are personal data of your contributors:
choose the identity mode deliberately. `--dry-run` prints exactly what would be uploaded.

* **Range.** The command asks the server which commits earlier builds came from and lists the
  commits since the newest one that is an ancestor of `HEAD` (`--since <sha>` names it
  yourself). The first build of a project has nothing to start from and sends the last 20
  commits (`--lookback`), flagged as not a complete range.
* **Shallow clones** do not fail the command: it sends what the clone has and reports the range
  as incomplete, and Argus says so in every answer that uses it. Fetch history in CI
  (`fetch-depth: 0` in `actions/checkout`, or deep enough to contain the previous release).
* **Monorepos.** Paths are sent as the repository has them. `--path-prefix apps/web` tells Argus
  that a stack frame `src/page.tsx` is `apps/web/src/page.tsx`; by default it is where `--dir`
  (the current directory) lies inside the repository.
* **Merges** send what the merge itself changed (conflict resolutions) and, as line ranges only,
  its diff against each parent, so line numbers of branch commits can be followed across it.
* **Bounds:** 200 commits (`--max-commits`, server limit 500), 300 files per commit
  (`--max-files`, 500), 100 hunks per file (`--max-hunks`, 200), 4 MiB per upload. What is cut is
  flagged (`files_truncated`, `hunks_truncated`, an incomplete range), never dropped silently.
* **One release, one commit.** Uploading the same release again from the same commit is a no-op;
  from another commit it is refused — give every build its own release name.
* Runs the local `git` with argument arrays (no shell), with external diff drivers and textconv
  filters disabled. Needs git ≥ 2.30 on `PATH`.

`collectCommits`, `uploadCommits`, `parseCodeowners` and `ownersOf` are exported for other build
systems. Protocol: `docs/protocol/commits-v1.md`.

## Verification status

| Integration point | State |
|---|---|
| Id format, validation, env precedence | unit-tested |
| Generated prelude defines the global; generated file is idempotent; foreign files are never overwritten | unit-tested (evaluated in a `vm` context) |
| Metro `withArgus`: polyfill list composition per platform, chaining, missing id | unit-tested against a structural config. **Not run in Metro**: that Metro (as shipped with Expo SDK 57) transforms a file under `<projectRoot>/.argus/`, includes it in the bundle and its source map, that Expo's serializer honours `getPolyfills` on every platform, and that the global is readable from Hermes bytecode |
| Next `withArgus`: `env`, source map flags, webpack hook chaining, config functions | unit-tested against plain objects, and run in `next build` (Next 15.5.29, `examples/next-trpc`): the generated id was found in both the browser and the server bundles and equals the uploaded set ids |
| Next upload at the end of the build | **run for real** against a local artifacts-v1 server, webpack: 2 manifests, 2 finalizes, each blob PUT once, 0 `.map` left under `.next/static`, server maps kept. Same with `--turbopack` and with `output: 'standalone'`. A 503 server: build passes with a warning by default and fails with `onUploadError: 'fail'`. No credentials: no output, no hook. **Not verified**: Next 15.4 itself (the hook was checked to exist in its package, not run), Next 16, rspack, `experimental-build-mode`, and symbolication of a Turbopack frame on the real server |
| `argus-build commits` and the commit upload of `withArgus` | unit-tested against real temporary git repositories (linear history, merges with and without conflicts, renames, deletions, shallow clones, a monorepo subdirectory, CODEOWNERS, bounds, identity modes, hostile file names); **run for real** in two `next build`s of `examples/next-trpc` (Next 15.5.29, webpack) inside a scratch repository against a local Argus server: the second build asked the server for the first build's commit, sent the 2 commits since, and the server ranked the commit that changed the failing line first. **Not verified**: a real CI checkout (`actions/checkout` depths), Turbopack and `standalone` builds (the hook is the same one the source-map upload uses), a Docker build context without `.git` beyond the unit test, git < 2.30, Windows |
| `argus-build init` | unit-tested in temp directories (detection, file contents, no overwrite, dry run, idempotency, DSN only into git-ignored files); run in a fresh TypeScript `src/` app-router project whose result passed a real `next build` including type checking, and in a minimal ESM Node project. **Not verified**: that the first event reaches a server from those projects (no server was run), the Expo steps, the pages router beyond detection |
| File discovery and set separation for Next / Expo export / iOS / Android | unit-tested on fixture trees shaped like the documented outputs; the Next layout also on real `.next` output of 15.5 (webpack and Turbopack). **Not verified**: `expo export` of SDK 57, Xcode / Gradle / EAS artifact locations |
| CLI arguments | unit-tested; additionally accepted by the real `argus artifacts upload --dry-run`, whose manifest showed the expected `platform`, `is_embedded`, `update_id`, `parent_artifact_set_id`, `name` and `bundle_name` for web, Next and Expo-export fixtures |
| dSYM / `mapping.txt` / `.so` handling by the Rust CLI | not exercised here (fixtures are placeholders, not real symbol files) |
| Whether the names produced here equal the file names in real runtime stack frames (OTA bundles loaded by expo-updates from its own storage path in particular) | **not verified**; if they differ, symbolication reports `missing_artifact` rather than a wrong line |
| A real upload followed by symbolication of a known frame | not done |
