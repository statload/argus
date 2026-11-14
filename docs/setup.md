# Setting an app up: discover → setup → verify

Three commands of `@getargus/build-tools` (`npx argus-build …`). They read the project with a real
parser (Babel's, for JS / TS / JSX; the YAML and JSON files as data), never call a network service
during discovery or setup, and say "could not determine" instead of guessing.

```bash
npx argus-build discover                         # read-only report (whole workspace or one app); --json for tools
npx argus-build setup --dir apps/web --dry-run   # the changes for every gap, as a diff
npx argus-build setup --dir apps/web --yes       # apply (inside apps/web only), journaled
npx argus-build setup --dir apps/web --undo      # put the files of the last run back
ARGUS_DSN=… ARGUS_API_KEY=<read key> npx argus-build verify --dir apps/web \
  --app-url http://127.0.0.1:3000 --browser "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
```

## 1. Discover

Finds the apps from the package manager's own workspace definition (`pnpm-workspace.yaml`,
`workspaces`), never by crawling the tree. An app is a package that runs `next`, `expo` /
`expo-router/entry` or `react-native`, or a Node service (a `start` / `dev` / `worker` script or a
Dockerfile `CMD` that runs `node` / `tsx` / `ts-node` / `bun` on a file). Everything else is listed
as a library.

Per app:

| What | How it is decided |
|---|---|
| Versions and support | installed version (node_modules, else the lockfile, else an exact declared version) classified with `packages/build-tools/src/setup/support-matrix.json` — the same rows `docs/VERIFICATION.md` shows (`scripts/doc_facts_check.py` fails when they differ). A row that needs a fact the tool does not know (router, bundler, `output`) never matches, so the answer is then "expected-unverified", not "supported" |
| Entry points | Next: `instrumentation.*` (server, Edge when there is a middleware that does not declare `config.runtime: 'nodejs'`, a route with `runtime = 'edge'`, or Edge entries in the build's `middleware-manifest.json`), `instrumentation-client.*` (browser). Expo: the root `_layout` behind `expo-router/entry` (or `main`), plus the native module. Node: every file a script / Dockerfile starts; compiled `dist/x.js` is mapped back to its source through `tsconfig` `outDir` / `rootDir`. Scripts other than start / dev / worker count as **script** entry points (one-off tools) |
| Connected? | the entry's import graph (static imports, `require`, literal `import()`, workspace packages and tsconfig `paths` resolved) reaches an Argus init call. An init inside a function counts only when a module-level call to that function is found (followed through up to four functions); an init under an `if` is "connected, conditional". Whether the init loads before the entry's other imports is reported (`order`) |
| Init calls | every `init` / `register` / `initClient` of an `@getargus/*` SDK in the app and the workspace code it loads (test files excluded), with where the DSN and release come from (literal, env variable, computed) |
| tRPC | the router the adapter (`fetchRequestHandler`, …) serves, followed across files and `...spread` procedure objects; every procedure with its full path and type; whether the adapter's `onError` is Argus' `createTrpcOnError()` (or a callback that passes its argument on to it). A router entry it cannot follow is listed as undetermined |
| BullMQ | queues, workers (also built through a project factory such as `createWorker(name, processor)`), job schedulers / repeatable jobs, queue names when the source states them, and whether each worker reports (`instrumentWorker` / `wrapProcessor`) |
| Artifact upload | Next: `withArgus` around next.config (uploads at the end of `next build`, Next ≥ 15.4) or an `argus-build upload` command; Expo: an `argus-build upload expo-export|ios|android` in package scripts, Dockerfiles or CI workflows; Node: not needed when the service runs its sources (tsx, ts-node, Node type stripping) or `--enable-source-maps`; what runs in production is the final stage CMD / ENTRYPOINT of the app's Dockerfile, without one the package scripts (`scripts.dev` never counts; when they disagree: undetermined) |
| DSN and keys | runtime (server env, `<meta>` from `ARGUS_BROWSER_DSN`) or build time (`NEXT_PUBLIC_` / `EXPO_PUBLIC_`); any upload / read / admin key under a public prefix, in `.env*` names or next.config `env` is reported (names only — values are never read out) |
| Flow suggestions | **guesses** from procedure names: mutations that read like core business actions (create, submit, pay, book …, also Turkish stems), admin / ops routers left out, at most five. Nothing is instrumented from a guess |

The `--json` output is the `DiscoveryReport` type exported from the package (`schemaVersion: 1`);
the fields are the ones in the table, `undetermined: [{ what, why }]` per app lists everything the
tool could not decide.

## 2. Setup

Presets (chosen from the app kind, or `--preset`):

| Preset | Changes |
|---|---|
| `next-trpc` | `instrumentation.ts` (Node + Edge `register`, `onRequestError`), `instrumentation-client.ts`, `withArgus()` outermost around whatever next.config exports (object, identifier, function, `withA(withB(cfg))`), `argusMetaTags()` into the root layout's `<head>` (runtime browser DSN; `--browser-dsn build` skips it), `onError: createTrpcOnError()` on tRPC adapters inside the app, and the Node steps below for worker entry points in the same package; when the app loads `ioredis` / `postgres` / `pg` / `bullmq`, a note to instrument each client instance where it is created (`instrumentRedis(new Redis(url))`, `instrumentPostgres(postgres(url))`), not a class or module from `instrumentation.ts`, which Next bundles apart from the route handlers (doctor warns on `instrumentRedis(Redis)` there) |
| `node-bullmq` | one init module, imported first by every service entry that is not connected (or the existing init module, reused); `wrapProcessor` + `instrumentWorker` on each BullMQ worker (or once in the project's worker factory); `--enable-source-maps` on a script that runs compiled output |
| `expo-router` | `@getargus/expo` in app.json `plugins`, `withArgus()` around metro.config (or a new one from Expo's default), an init module imported first by the root layout, `eas-build-on-success` (`argus-build eas-build-hook`) and `argus:update` (`argus-build eas-update`) scripts; Release builds upload their own symbols from the plugin's Xcode phase / Gradle task |

All presets install the missing SDKs with the detected package manager (`--no-install` to skip;
`--packages-from <dir>` installs packed `.tgz` files instead of registry versions), add `.argus/`
to `.gitignore`, and list the variable names (no values) in `.env.example`.

Rules:

* **Inside the app only.** Every write is checked to be inside the app directory; the package
  manager's lockfile is the one exception (it is journaled too). A tRPC adapter or worker in a
  shared workspace package becomes a manual step.
* **Never a guess.** Each edit parses the file and splices at the node it changes; a shape it does
  not recognise (`export default function`, two exports, an adapter with its own `onError`, an
  existing non-Argus `instrumentation.ts`, an `app.config.js` function that sets its own plugins,
  a Metro config exported as a function, tsconfig.json) is refused and printed as a manual step
  with the snippet.
* **Idempotent.** A second run plans nothing.
* **Undoable.** Each applied run is recorded in `.argus/setup/journal.json` (content before, hash
  after); `--undo` restores the last run byte for byte and refuses a file changed since.
* **Business flows** are yours: `--flow <procedure>` prints where and how to wrap that procedure in
  `startOperation(…, { critical: true })`; nothing is instrumented automatically.
* `--with-verify-route` adds `app/api/argus-verify` and `app/argus-verify` (404 unless the server
  runs with `ARGUS_VERIFY=1`) for `verify`; `--undo` removes them.

## 3. Verify

`verify` uses the DSN and a read key from flags or the environment (they are sent to the Argus
server only, never written anywhere). Checks, each with cause and fix when it fails:

1. DSN parses, server answers `/health`.
2. Read key sees the project.
3. A labelled test error sent by the tool arrives as an issue (link printed).
4. With `--app-url` and the check route: the app's own server error arrives, carries a release, and
   resolves to the route's source line (artifact matched).
5. With `--browser`: the check page fails in headless Chrome; the browser error arrives, resolves to
   its source line, and its trace holds the server's spans.
6. `--expect "<title>@<file>:<line>"`: any error the app produced (a tRPC procedure, a BullMQ job)
   arrived and resolves to that line.

## 4. Doctor: why does Argus not show the error?

`argus-build doctor` answers it from every vantage point it can reach and prints one report (ADR 0022; the JSON
schema `argus.doctor` v1 and the server's and the SDK's documents are in `docs/protocol/diagnosis-v1.md`):

```sh
ARGUS_API_KEY=<read key> npx argus-build doctor --dsn "$ARGUS_DSN" --project shop \
  --app-url https://shop.example --browser "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  [--click '#checkout'] [--event <id> | --issue <id>] [--release web@1.4.0] [--minutes 30] [--json]
```

| Vantage | Needs | Finds |
|---|---|---|
| the app's code | run in the app (or `--dir`) | no init, init twice, DSN not wired, entry points not connected, upload step missing, secrets in client code (every `discover` gap) |
| the network path | `--dsn`, `--app-url` | DSN does not parse, key of the wrong kind (from its prefix), host does not resolve / TLS / refused / not Argus, key refused (401 revoked or unknown, 403 wrong kind; a probe that stores nothing), CORS preflight refused for the app's origin, the page's CSP without the Argus origin in `connect-src` |
| inside the running app | `--browser` + `--app-url`, or `--diagnostics <file>` | the SDK's own `getDiagnostics()`: disabled (no DSN at runtime), last delivery failure (401 / 403 / 429 / DNS / TLS / CSP / blocked), queue depth and drops, init count and SDK copies, release and artifact set id, native module and persistent queue (React Native: write `JSON.stringify(await getDiagnostics())` to the log or a file and pass it); with `--browser`, what Argus stored for the page's origin (IndexedDB databases, storage keys, cookies — by name, nothing opened): "SDK disabled: no DSN; nothing stored on this device", or a warning when a disabled SDK left storage behind |
| the Argus server | a read key (`ARGUS_API_KEY`) | `GET …/diagnose`: did anything arrive, what was refused or dropped and why, jobs waiting (a stopped or lagging worker) or dead-lettered, the issue resolved / merged, symbolication with the artifact diagnosis, browser → backend trace, SDK self-reports, client clock skew |

Every check is `pass`, `warn`, `fail` or `unknown` (not reachable from here — never "probably fine"), with the
evidence and, for every warn and fail, the cause and the fix. Exit code 1 when a check fails. The server side alone is
`argus diagnose --project <p> [--event <id>]` or the MCP tool `diagnose_integration`.

The check functions of `verify` (`src/setup/verify.ts`) stay as they are; `doctor` reuses `discover`, the artifact
diagnosis of `verify --event`, and the SDK's own diagnosis code.

## What has run for real

`scripts/doctor-real-e2e.sh`: `doctor` against a real `next build` of `examples/next-trpc`, real Chrome and a real
server and worker, with one fault at a time (CSP, CORS, DSN missing at runtime, upload key in the DSN, `traceparent`
stripped, worker stopped); results in `docs/VERIFICATION.md` (key G5-DOCTOR).

`scripts/setup-real-e2e.sh` (clean `examples/setup-next-trpc`, real Argus) and
`scripts/setup-expo-e2e.sh` (clean `examples/setup-expo-router`, up to `expo export` and the upload
dry run); results in `docs/VERIFICATION.md` (row `argus-build discover / setup / verify`).
Device-only for Expo: the native module in a development / release build and a crash on a
simulator or phone — `scripts/ios-crash-matrix.sh` / `android-crash-matrix.sh` cover that for
`examples/rn-expo`, not for an app set up by this command.
