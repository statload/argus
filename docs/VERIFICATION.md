# Verification and support

The one place that says which versions are supported and how far each feature has really been verified.
`docs/STATUS.md` keeps the run records and measurements this page cites; `docs/scope/backlog.md` keeps the work
order. Where they disagree with this page, this page was checked against code, CI and git history on 2026-11-13
(see [Corrections](#corrections-2026-11-13)). `scripts/doc_facts_check.py` (CI) fails when the facts marked
below drift from the code.

## How to read it

**Supported** means CI or a recorded real run exercised that exact version. **Expected, unverified** means it is
inside a range the package declares (or nothing excludes it), but nothing here has ever run it. **Unsupported**
means outside a declared range, or known not to work. Nothing else is implied: "supported" is not a promise for
versions next to the ones listed.

The five rungs of the feature table:

| Rung | Means | Counts as evidence |
|---|---|---|
| 1. Implemented | code exists on `main` | a path |
| 2. Automated tests | a test runs in CI on every push | a test file in a CI job (`ci.yml`) |
| 3. Real framework build | a real build of the framework ran it: `next build` / `next start`, an Expo Release build with Hermes, real Chrome | a script + a recorded run |
| 4. Device | ran on a simulator / emulator (**virtual**) or a **physical** device | a script + a recorded run, naming the device |
| 5. Production | observed in real traffic of a production application | a record of that traffic |

"Recorded run" means a run written down in `docs/STATUS.md`, an ADR or a commit message, with date and commit.
The device and real-build scripts are run by hand on a macOS development machine; **none of them runs in CI**.
No production application sends to Argus yet, so rung 5 is "no" everywhere (staging and development traffic is
noted, and is not production).

## Evidence keys

| Key | What it is | Last recorded |
|---|---|---|
| CI-rust | `ci.yml` job `rust`: ubuntu-24.04 x86_64, `postgres:18` service, Rust 1.99.1; `cargo fmt`, `clippy -D warnings`, `cargo test --workspace --locked` (unit + every `crates/e2e/tests/*.rs` against real Postgres, HTTP server, worker) | run 43481303673 at `ec6f42c`, green: 494 passed, 5 ignored (the ignored ones are measurements and the real-provider test) |
| CI-js | `ci.yml` job `js`: ubuntu-24.04, Node 24; `pnpm -r build`, `typecheck`, `test` (vitest; `node:test` for `@getargus/expo`) | same run: build-tools 86, dashboard 113, core 130, expo 7, browser 74, node 122 + 8 skipped (the real `pg` / `redis-server` driver tests need `PG_URL` / `redis-server`, which CI does not have), react-native 159 |
| CI-core | `ci.yml` job `mobile-core`: macos-15; `scripts/mobile-core-build.sh` (XCFramework + 3 Android ABIs), link smoke, size budget, `native-core.js check` | same run, green |
| CI-image | `image.yml`: Docker image on ubuntu-24.04 (amd64) and ubuntu-24.04-arm (arm64); smoke of the image and of the Compose profile (Postgres 18, migrate, server, worker, bootstrap) | run 43481303755 at `ec6f42c`, green |
| P1 | `scripts/p1-real-e2e.sh` + `p1-real-e2e-check.py`: `examples/next-trpc` with real `next build` / `next start` (Next 15.5.29, webpack, App Router), tRPC 11.28.0, BullMQ 6.7.5, ioredis 5.11.1, `pg` 8.23.1, Postgres 18, `redis-server`, headless Chrome (macOS; version not recorded), Node 24 | STATUS "F11" (three runs) and "F7 / F10", 2026-11-13, `f94e27d` |
| BUILD | `@getargus/build-tools` README "Verification": Next upload run for real with webpack, `--turbopack`, `output: 'standalone'` against a local server | before 2026-11-13; commit not recorded |
| BIN | the real `argus` binary against its own Postgres with hand-built input (`argus send`), no SDK | STATUS "F2", "F8 / F9", 2026-11-13 |
| IOS-SIM | `scripts/ios-build-example.sh` + `ios-crash-matrix.sh`: `examples/rn-expo`, Release, Hermes, Expo SDK 57 / RN 0.86.3, iOS 26.4 simulator (iPhone 17 Pro) | STATUS "F7 / F10": 7/7 at `bd77b6b` and `f94e27d`, 2026-11-13 |
| AND-EMU | `scripts/android-build-example.sh` + `android-crash-matrix.sh`: Release + R8, Android 14 / API 34 emulator (arm64-v8a); also Android 10 / API 29 emulator | API 34: STATUS "F7 / F10", 7/7 at `f94e27d`; API 29: commit `b8cad8e`, 2026-11-12 |
| AND-PHYS | `scripts/android-crash-matrix.sh` on a physical General Mobile G510, Android 12 / API 31 | commit `b8cad8e`, 2026-11-12; one device, one run, no log in the repo |
| OTA | `scripts/ota-test.sh android\|ios` (real expo-updates, local update server); `scripts/eas-ota-test.sh` (real EAS Update) | STATUS RFC §23 "Aynı release, farklı OTA / rollback"; EAS on the Android emulator only |
| G7-SYMBOLS | `examples/rn-expo` built with NO manual upload step: iOS `xcodebuild` Release for the simulator (iPhone 17 Pro, iOS 26.4) and Android `gradlew assembleRelease` (R8 on), no set id given, no `argus` binary; the `@getargus/expo` Xcode phase / Gradle task generated the id and uploaded; app run on a dedicated simulator and a read-only instance of the API 34 AVD; `eas-build-on-success` run as EAS runs it (`npm run`, EAS built-in variables) against those outputs; OTA 1 → OTA 2 → rollback with `argus-build eas-update --no-publish` and the local update server; an OTA published without the upload key, its event diagnosed, then re-resolved after the upload | 2026-11-14, `docs/evidence/g7-mobile-symbols-2026-11-14/`, STATUS "G7". Results: iOS JS → `App.tsx:92`, native → `CrashLabModule.swift:14` (dSYM 7b89b552…); Android JS → `App.tsx:92`, Java → `CrashLabModule.kt:22` (R8), `.so` → `crashlab.cpp:9 ← :17` (build id 78d65c5e…); OTA 1 / 2 / rollback → `App.tsx:95 / 100 / 95`; late upload → `App.tsx:97` after `derived_version` 2. **No real EAS cloud build, no real `eas update` with these hooks** |
| G5-DOCTOR | `scripts/doctor-real-e2e.sh`: real `next build` of `examples/next-trpc` (withArgus upload), `next start`, real headless Chrome, a real `argus server` + `argus worker` (separate processes) on Postgres 18, `scripts/doctor-fault-proxy.mjs` breaking one thing per case; plus `scripts/rn-metro-bundle-check.sh` (`expo export` ios + android of `examples/rn-expo` with the packed SDKs) | 2026-11-14, macOS, STATUS "G5". Passed: healthy (all network checks, the SDK in the page, arrival, 2 of 2 failed browser requests joined their server trace); CSP (`network:csp` and the SDK in the page: `csp_blocked`); CORS refused by a proxy (`network:cors` and `delivery_fetch_failed`); DSN missing at runtime (`no_dsn`); upload key in the DSN (`network:dsn`, probe 403, key never printed); `traceparent` stripped (`trace_link` fail); worker stopped (`processing`: symbolication lane, 3 due, 70 s, "no worker"). `expo export`: `getDiagnostics()` with its native-module / queue rules bundled by Metro. **No device run of the diagnostics; init twice not in the real run** |
| G6-MATRIX | `scripts/crash-matrix/matrix.json` (29 scenarios × 9 configurations = 81 cells per platform) run by `scripts/{ios,android}-crash-matrix.sh` → `scripts/crash-matrix/run.py` (own network proxy: offline / ACK dropped after commit / response held while the app is killed / every second upload reset; host actions: SIGKILL, reinstall over the running app, ANR). `examples/rn-expo` Release builds (Expo SDK 57 / RN 0.86.3, Hermes, react-native-mmkv 4.3.2) uploading their own symbols, Rust core off and on, on a dedicated iOS 26.4 simulator (iPhone 17 Pro) and a read-only instance of the API 34 emulator AVD (arm64) | 2026-11-14, `docs/evidence/g6-crash-matrix-2026-11-14/`, STATUS "G6", ADR 0023. Final runs: iOS core off 39 passed, 3 not_supported, 2 covered_by (all green); iOS core on 33 passed, 2 covered_by, 1 not_applicable, 1 harness failure (`core-native/prejs`: the arming launch never ran; passes alone); Android core off 44/44; Android core on 36 passed, 1 not_applicable. After the rebase on `main` 5efad62: Android core off 9/9 and iOS core on 6/6 (representative slice incl. ANR, SIGKILL, tombstone, consent withheld), `exit_kind` / `evidence` read back through the API; captured batches → `fixtures/wire-compat/react-native-0.5.0-native-reports.json`. Physical Android: see G6-PHYS; physical iPhone: not run (signing) |
| G6-PHYS | `scripts/crash-matrix-device.sh android <serial>`: the G6 matrix (both builds) on a physical **General Mobile G510, Android 12 / API 31** (arm64-v8a, MediaTek, not rooted), USB + `adb reverse`, local Argus | 2026-11-14, `docs/evidence/g6-crash-matrix-physical-2026-11-14/`, STATUS "G6 fiziksel". Core off 42 passed, 1 not_run (`sigkill`: no root), 1 failed → harness (`corrupt_reports`: the phone's "app has stopped" dialog; harness now answers it, then passed); core on 35 passed, 1 not_applicable, 1 same harness case (passed after). Found on the phone and fixed: one crash counted twice when the crash dialog is answered > 10 s later (exit record `match_uncertain`, verified on the phone: one crash + one observation). Play Protect holds `adb install` (harness answers "Don't send" for the app). Real ANR dialog answered: `anr` with thread dump. iPhone: not run |
| FULLSTACK-DEV | `scripts/fullstack-matrix/run.mjs` + `matrix.json` (40 scenarios): physical G510 (Android 12) running `examples/rn-expo` Release (real `@trpc/client`) → tRPC 11 backend on `@getargus/node` (middleware `classify` / `subject`, `instrumentPg`, `instrumentRedis`, `instrumentHttp`, `instrumentBullmq`) → Postgres 18, two redis-servers, partner stub → two BullMQ 5.76.9 workers; local Argus behind a recording ingest proxy; read back through DB, event API, causal graph, dependency context, traces, monitors, `argus-build doctor`, `argus diagnose`, MCP | 2026-11-14, `docs/evidence/fullstack-device-2026-11-14/`, STATUS "Full-stack". Three runs, each 37 passed / 3 failed, the same three each time (open findings: `dep_http_reset` parent span lost, `privacy` free-text password / token, `grouping`). Fixed on the way: first request per run untraced on Expo's native fetch, abort / timeout outcome on it. Triage with the real provider: not run (key needs an `anthropic-workspace-id` header Argus cannot send; 0 USD) |
| G16-OPS | `crates/e2e/tests/operations.rs` (job metrics per lane / kind through a real worker incl. its loop, project scoping, read key refused, other tenant absent, `/metrics`; alarms produced for real: lagging lane, dead letter, missing artifacts, refused upload; capacity snapshot across tenants) + unit tests of `job_metrics`, `ops`, `capacity` + `deploy/test/install_test.sh` (backup verdict, notification rule, alarm-check with stubbed Docker / webhook, compose passes `ARGUS_INGEST_RATE` / `BURST`) | 2026-11-14, macOS, Postgres 18.3; ADR 0027. `cargo test --workspace`: 614 passed, 0 failed, 6 ignored. Not run: the `backup.sh` failure marker (bash 3.2 here; runs on bash ≥ 4), `alarm-check` on a real installation (install-scenario, CI / AWS) |
| G16-LOAD-LOCAL | `scripts/capacity-load/local.sh` (own Postgres cluster with `fsync=on`, `argus server` + `argus worker` as two processes, release build, stand-in model for triage) driving `run.py` with `mix.json` | 2026-11-14, Apple M2 shared with other work (load average 16–65): **a smoke run, not a capacity figure**; numbers in STATUS "Ölçümler / G16" |
| G16-SDK-COST | `scripts/sdk-cost/run-all.mjs`: local ingest sink; Node SDK through `examples/node-basic` (cold start, memory, wire bytes, CPU per event); browser SDK on `examples/web-basic` in headless Chrome 157 over CDP against a stubbed baseline; `node-memory-growth.mjs` heap slope of a long-lived worker with ingest up, down, and without the SDK | 2026-11-14, Apple M2, Node 24.22.2; STATUS "G16: SDK maliyeti". Found: unbounded spool-write backlog with ingest down (fixed `58205cc`; sink down at ≈ 500 events/s passes after, failed before). RSS: see G16-SDK-MEMORY. Not run: mobile frame time, battery, mobile memory (need a device) |
| G16-DEP-COST | `SDK_COST_PG=postgres://postgres@127.0.0.1:54495/argus SDK_COST_REDIS=redis://127.0.0.1:57360 SINK_PORT=57361 node scripts/sdk-cost/dependencies.mjs` (own PostgreSQL 18 via `scripts/dev-pg.sh`, own `redis-server` 8.10.3, local ingest sink): `pg`, postgres.js, ioredis, BullMQ — off (no SDK) / in a request / outside one / installed without `init`, one child per variant, 7 interleaved rounds; wall and CPU µs, allocated and retained bytes per call; checks that the failed call's span and the stats counts reached the sink | 2026-11-14, Apple M2 loaded by parallel work (load average 60–300), Node 24.22.2; STATUS "G16: bağımlılık çağrısı başına maliyet". Fixed: Redis shape fingerprint per command (`d140777`), BullMQ identity built twice (`88e78fc`). Open: ring event build per call in a request, delivery batching of job spans, a small residue with ingest unreachable. Not run: an idle machine, a remote database |
| G16-SDK-MEMORY | `node-memory-growth.mjs` with its concurrent no-SDK worker and RSS regression bound (45 MiB ingest up / 80 MiB down from three 600 s runs, spread 0.9 / 2.8 MiB; `RSS_OVERHEAD_MAX_MIB` overrides), heap spaces per sample; `--trace-gc-nvp` and allocation sampling (inspector `HeapProfiler.startSampling` incl. collected objects) per code path; matched 600 s runs of `1354eba` against this change; `packages/sdk-core/test/memory-cost.test.ts` (`SpoolIndex` against `planPrune` over random put / re-put / delete / prune sequences, key-verdict cache incl. a changed extra list, ids, batch hoisting), `packages/sdk-node/test/file-spool.test.ts` (open segment, idle close, removal / rotation / compaction while open, prune order persisted) | 2026-11-14, Apple M2 shared with other work, Node 24.22.2: cause is V8's young generation (`new_space` 1 → 64 / 128 MiB) driven by SDK allocation (≈ 3.2 / 7.2 MiB/s, now 2.2 / 1.5 MiB/s). RSS over the no-SDK worker at ≈ 153 events/s: ingest up +50.6 → +38.0 MiB, down +158.3 → +66.1 MiB. The owner's 30 MiB target is not met (V8 young-generation sizing; accepted by the owner 2026-11-14, host option `--max-semi-space-size` in the Node SDK README: +24 / +36 MiB measured with `=8`); the regression bounds pass (up 38.0–38.9, down 66.1–68.9 MiB). See STATUS "G16: SDK maliyeti" |
| G13-LOOKS | `crates/domain/tests/repeated_looks.rs`: the worker's windows (last 24 h else since appeared), concurrent baseline and state machine on null traffic (target and baseline share one rate), 4 looks per hour for 14 days; rates 1–30 %, 3–100 sessions/h, 1:1 and 1:5 staged; error escalations on cumulative counts; power on 7 real breaks. `--release --ignored --nocapture` prints the grid; a smaller grid runs always | 2026-11-14, ADR 0030: per look 118 / 4 800 keys with a false incident in 14 days, with the confirmation 3 / 4 800; escalations 66 / 2 700 → 6 / 2 700; every break found (100 / 100 each). **Durations not simulated** |
| G13-SCENARIOS | `scripts/release-scenarios.sh`: one project per situation of `scripts/release-scenarios/scenarios.json` on a real `argus server` + `argus worker` (Postgres 18), traffic through the real SDK (`ArgusClient` + `runInOperation`, one client per release, one session per user; SDK loss = failing transport + small spool, ingest loss = project quota), the old release's rollups moved 30 h back (as e2e `age`); `check.py` reads release health, signals, error verdicts, fix verification and the release list back through the API | 2026-11-14, Apple M2 shared with other work, Postgres 18, Node 24: every situation named correctly (healthy / regressed / incident / low_traffic / telemetry_loss ×2), none of the look-alikes called a regression by release health, the signal or error verdicts or the release list; `docs/evidence/g13-release-scenarios-2026-11-14/`, STATUS "G13". Not run: real SNK traffic, a backend-only (sessionless) scope |
| G16-LOAD-AWS | `scripts/capacity-load/aws.sh run` (with the owner's go-ahead): a fresh t4g.small (unlimited CPU credits, 30 GB gp3, Ubuntu 24.04 arm64) with the release bundle installed by `deploy/install.sh` (Lite stack, Postgres 18.7, fsync on), load from a t4g.medium in the same subnet; two runs on two fresh machine pairs, everything deleted after (`aws.sh leftovers`: none) | 2026-11-14, eu-central-1, bundle `0.0.0-dev.1354eba`, `docs/evidence/g16-capacity-aws-2026-11-14/`, STATUS "G16: üretim biçiminde kapasite". Full run (seed 535,600, sizing, ladder, 120 min soak, backup): 50/s processed in full but ACK p95 228 ms, so no step sustained by ADR 0027's 200 ms rule; soak: no memory growth; 1,997 bytes / retained event, WAL 8,921 B / event. Ladder run (ACK recorded, not gating): **167 events/s sustained** (ACK p95 151 ms), 253/s fell behind (235.9 processed, lag 14.9 s); `argus capacity`: grow before peaks reach 117 events/s; disk binds first (≈ 7 events/s average at 14-day retention on 30 GB). **Not run:** a 2 M-event seed (stopped at ≈ 0.5 M, harness defect fixed), staging's steady-state volume, other instance types, a real triage model; cause of the low-rate ACK outlier not examined |
| G15-DASHBOARD | `scripts/dashboard-check/`: `server.sh` (own Postgres 18 cluster, `argus server` + `argus worker` serving the built dashboard, projects shop / bulk / empty, an owner and a viewer login), `seed.py` (invented data: 1 972 events of two web and two API releases, proven and inferred causal links, flows, dependency failures, flags, commits + CODEOWNERS, a fix attempt, unsymbolicated errors, quota drops, an unreachable alert target; 12 000 issues in `bulk`), `shots.mjs` (Playwright, headless Chromium 1248 at 1280 and 390 px: 28 screens × normal / empty / large / missing / expired / permission / error states, keyboard-only issue list → investigation → causal chain) | 2026-11-14, Apple M2, debug build: **180 of 180 checks** (`docs/evidence/g15-dashboard-2026-11-14/checks.json`, 68 screenshots). Component tests run against answers recorded from the same server (`apps/dashboard/src/mock/recorded/shop.json`). Not run: a real screen reader, Firefox / Safari, a production deployment |
| G12-CALIBRATION | `crates/e2e/tests/coverage_calibration.rs` over `fixtures/calibration/coverage-cases.json`: 18 cases built from recorded SDK batches (`fixtures/wire-compat`), each with what a G6 crash-matrix cell, an SDK code path or a server setting is known to have lost; one project per case; run against this change and, with `ARGUS_CALIBRATION_SIDE=before` and the server crates of `e49be16` in the working tree, against the code before | 2026-11-14, macOS, Postgres 18; `docs/evidence/g12-coverage-calibration-2026-11-14/`. Of 9 cases with missing evidence: false `high` 6 → 2, presented as complete 6 → 1, the dimension holding the loss `complete` 6 → 1; false low of 9 complete cases 4 → 3. Remaining: a destroyed iOS crash report (no SDK sees it); a retention-shortened session keeps `high` (a note) but is not complete. Losses reproduced on real batches, not observed in production |
| G12-LIMITS | `crates/e2e/tests/evidence_limits.rs`: the limits block of 4 cases with missing evidence read through the API route, MCP `get_coverage` over `/mcp`, the dashboard's request (session cookie), the bundle, the handoff JSON and Markdown — identical; late spans re-examine stored links (bounded, idempotent); clocks days apart; retention / deletion inside a session; parallel operations. `apps/dashboard/src/test/limits.test.tsx` renders the server's block (`fixtures/limits/medium-failed-request.json`, asserted equal to server output by the e2e test) | 2026-11-14, macOS, Postgres 18, local; not yet in a CI run |
| G10-MATRIX | `scripts/bullmq-matrix/matrix.json` (16 scenarios; 41 runs with Argus on BullMQ 5.76.9 and 6.7.5, each against a baseline run without Argus) run by `scripts/bullmq-matrix/run.mjs`: own `redis-server` 8.10.3 (port 56310), `examples/node-jobs` (ioredis 5.11.1, postgres.js 3.4.9, Drizzle 0.45.2, Node 24.22), own PostgreSQL 18 (54483), forwarded to an own Argus (`argus all`, port 56320) and every error event read back through the API | 2026-11-14, `docs/evidence/g10-bullmq-matrix-2026-11-14/`, STATUS "G10", ADR 0024. SDK side 41/41; server read-back 39/41, the two misses were the checker comparing `WRONGTYPE` with the server's class `wrongtype` (fixed, rerun 2/2). CI does not run it (needs `redis-server`) |
| G8-MATRIX | `scripts/next-matrix/matrix.json` run by `scripts/next-matrix.sh` → `scripts/next-matrix/run.mjs`: `examples/next-matrix` (Next 15.5.29, App Router, React 19.3.1) built for real five ways — webpack, `--turbopack`, `output: 'standalone'` with each bundler, `@getargus/node` in `serverExternalPackages` — with withArgus uploading the maps; the real server (`next start` or the standalone `server.js`); server cells over HTTP (RSC, SSR of a client component, route handler, streaming, Edge page, Edge route handler, server action); browser cells in Playwright 1.64.1 Chromium 156, Firefox 157 and WebKit 27.2 (headless, macOS) for webpack and Turbopack, Chromium for the other three (uncaught, rejection, error.tsx, global-error.tsx, client navigation, navigation to a failing server component, SSR / streamed failure seen in the browser, hydration mismatch, chunk load refused, version skew across two builds, error then navigate away / close the tab / keepalive refused → sendBeacon, IndexedDB + Web Storage blocked, offline, strict CSP, a static page, SDK on vs `?argus=off`); a real `argus server` + `argus worker` on Postgres 18; a recording proxy between browser and Argus. Checked per occurrence: count, mechanism, attributes, the build's own artifact set id and release, top in-app frame (file, line, function); no issue that no cell explains | 2026-11-14, `docs/evidence/g8-next-matrix-2026-11-14/`, STATUS "G8": final full run 228 passed, 5 reported (Edge capabilities), 1 failed (the matrix's own Firefox bfcache probe, fixed and re-run), 1 not run; delivery cells (navigate away, tab close, browser quit, beacon fallback, next visit from storage) 1 590 repetitions in three engines, 0 lost, each stored once (`delivery-100.json`). **CI (`next-matrix.yml`, called by ci.yml, also `workflow_dispatch` with filters): first run 43605539661 221 passed, 8 failed (doctor's Chrome did not start on the runner; Playwright's Chromium tab close hung) — both fixed, not yet re-run on the runner; real Safari, mobile browsers, Vercel and Next 16 never run** |
| BULLMQ-PRODUCER-LINK | `instrumentBullmq` producer patch (`Queue.add` / `addBulk`, `FlowProducer.add` / `addBulk`): `packages/sdk-node/test/bullmq.real.test.ts` (real BullMQ 5.76.9 and 6.7.5, own `redis-server` on a free port: plain `add`, `addBulk`, a flow inside a request span linked; caller's options unchanged; no span → no trace; `withJobTrace` + patch → one trace) and the producer case in `test/integrations.test.ts`; the G10 matrix with `retry_success` now queued inside a request span (`linked_to_request`): `REDIS_PORT=57320 INGEST_PORT=57321 APP_DATABASE_URL=… node scripts/bullmq-matrix/run.mjs` | 2026-11-14: tests 10/10 + 1 pass, the linking ones fail on the code before; matrix 40/41 pass against the no-Argus baselines, `scheduler_server` not run (needs `ARGUS_URL`); `retry_success` auto fails on the code before (attempts not linked) |
| G17-SCRUB-SCOPE | Scrubbing scope of the owner decision of 2026-11-14 (ADR 0031, wire-v1 §10 rules 3, 4, 7, 8): `packages/sdk-core/test/scrub-shapes.test.ts` (every credential shape, the secrets-after-their-name forms incl. the real-phone privacy strings of `scripts/fullstack-matrix`, IBANs of seven countries compact and printed, IPv4 / IPv6, and the look-alikes each rule must keep), `fixtures/conformance/scrub.json` replayed byte for byte by TypeScript and `crates/mobile-core/tests/conformance.rs`, its ASCII text cases by `crates/domain` (`ascii_text_is_scrubbed_exactly_as_the_sdks_scrub_it`), `domain validate::tests::credentials_ibans_and_ip_addresses_are_masked_whatever_the_client_sent`, `crates/e2e/tests/security_scrub.rs` (local Postgres 18) | 2026-11-14 on a loaded development machine: all green; cost `scripts/sdk-cost/node.mjs` (three interleaved before / after pairs): emit-only CPU per event +3 to +6 µs (file spool 37.2 / 36.9 / 33.5 → 42.2 / 42.6 / 36.3 µs), whole send path +4 to +8 µs (≈ 5 %); not in a CI run yet |
| G9-LOAD | `scripts/trpc-load-e2e.sh` + `scripts/trpc-load-check.py`: a real tRPC 11.28.0 server (fetch adapter behind `node:http`, `@getargus/node` `wrapFetchHandler` + `createTrpcMiddleware` + `createTrpcOnError`, one options object with `classify` and `subject`) and real tRPC clients (`httpBatchLink`, one client per batch, `@getargus/node/http` fetch instrumentation) in two processes, against a real `argus server` + `argus worker` on Postgres 18; the checker reads the stored events, the worker's `causal_links` and the causal-graph API | 2026-11-14, macOS, Node 24.22, STATUS "G9", ADR 0025. Two runs, both green: 24 users × 6 batches (144 concurrent HTTP batches, 561 calls, 447 failed; 2,013 events stored) and 32 × 8 (256 batches, 1,012 calls, 783 failed; 3,622 events; 957 causal links: 358 `procedure_call` proven, 599 `procedure_call_ambiguous` for the 269 client errors whose request called the same failing procedure more than once). Every client error, request, handling, call span (`batch_index`, user from the tRPC context), server error (code, class, cause chain) and link matched its call; no input / context value stored |
| SPLIT-DEPLOY | Split deployment (ADR 0032): `deploy/test/split_caddy_test.sh` (`Caddyfile.split` in the real Caddy 2.11.8 binary, release checksum verified, stub upstream, per hostname × route class from `deploy/routes.tsv`, traversal, spoofed forwarded-for, no TLS for the private name on 443), `deploy/test/routes_test.py` (route classes = server routes = isolation inventory), `deploy/test/cloudflare_test.py` (`deploy/cloudflare/setup.sh` against a mock of the Cloudflare API v4), `deploy/test/deploy_remote_test.sh` (on-server part of `deploy.sh`, docker / aws stubbed), `deploy/test/install_test.sh`, `packages/build-tools/test/doctor.test.ts` (two hostnames) | 2026-11-14, macOS: 227 / 227, 6 / 6, 2 / 2, 24 / 24, 107 / 107, 138 / 138; STATUS "Üretim: özel dashboard". **Not run against Cloudflare** (API, Access login, tunnel token check, claude.ai through the bypass, 100 MB body limit); not run on AWS |
| ACK-DEV | `scripts/android-ack-loss-test.sh` (proxy drops the response after commit) | STATUS RFC §23 "ACK kaybı", Android emulator |
| CORE-DEV | `scripts/mobile-core-device-check.sh ios\|android` (Rust core on) | backlog B2, ADR 0009: iOS 26.4 simulator, API 34 emulator |
| REC-DEV | `scripts/mobile-recorder-crash.sh ios\|android` | STATUS "F7 / F10", 2026-11-13 |
| CI-packages | `ci.yml` job `packages` (`scripts/sdk-release/test-packages.mjs`, `test-publish-flow.mjs`): tarballs packed as the publish job packs them, with the Rust core of job `mobile-core`; static checks; published to a local registry and installed with npm into clean projects (Node 24 ESM / CJS, TypeScript 5.9.3 bundler / node16, esbuild 0.27.7, `examples/rn-expo` with Expo 57 / RN 0.86.3 under Metro and `expo prebuild`); the publish flow with injected failures | not yet run in CI (added on the G3 branch); local run 2026-11-14 on macOS, all checks green (backlog G3) |
| METRO | `scripts/rn-metro-bundle-check.sh`: packed `@getargus/react-native` under real Metro (`expo export`), both platforms | STATUS "F7 / F10" (branch verification at `f94e27d`) |
| STAGING | Argus staging: AWS t4g.small, Amazon Linux 2023 arm64, Compose profile (`deploy/aws/*`) | measurement 2026-11-12 (STATUS "Gerçek donanımda ölçüm"); runs `main` at `8f118c8` since 2026-11-13 (reported by the integration session) |
| SETUP | `scripts/setup-real-e2e.sh`: clean `examples/setup-next-trpc` (Next 15.5.29, tRPC 11.28.0, BullMQ 6.7.5, ioredis 5.11.1, npm) → `argus-build discover` → `setup --yes` (SDKs packed from the checkout) → real `next build` (maps uploaded by withArgus) → `next start` + worker (Node 24 type stripping) → `argus-build verify` with headless Chrome → `setup --undo`; real `argus all`, Postgres 18, `redis-server`, macOS | 2026-11-13, local run on the `G2/G19` branch: 18 / 18 checks passed, undo restored every file |
| SETUP-EXPO | `scripts/setup-expo-e2e.sh`: clean `examples/setup-expo-router` → discover → setup → real `expo export --dump-sourcemap` (ios + android) → ids in both bundles → `argus-build upload expo-export --dry-run` → undo; Expo 57.0.33, RN 0.86.3, npm. `@getargus/expo` packed without the prebuilt Rust core. No native build, no device | 2026-11-13, local run on the `G2/G19` branch: passed (both bundles carry their set id; dry run lists Hermes bundle + map per platform; undo restored every file) |
| NEXT-LAYERS | Where `instrumentRedis` / `instrumentBullmq` / `instrumentPostgres` / `instrumentPg` must be called in a Next app. Scratch App Router app (not committed): `instrumentation.ts` `register()` + two route handlers + a shared client module; real `next build` + `next start`, Next 15.5.29, webpack and `next build --turbopack`; ioredis 5.11.1, BullMQ 6.7.5, postgres.js 3.4.9, `pg` 8.23.1, own `redis-server`, a dummy ingest; postgres.js against a closed port (a failed statement is always sent). Each mode read patch markers / prototype identity in the routes, the in-process dependency counters and the events that reached the ingest | 2026-11-14, macOS, Node 24, on `e1f200b`. Default `serverExternalPackages` (Next's list has `pg`, not `ioredis` / `bullmq` / `postgres`), both bundlers: class-level calls in `register()` patched only the instrumentation copy — the routes' `Redis.prototype`, `Worker.prototype`, `Query` were other objects, unpatched; 0 route commands / statements counted (only the connection created in `register()`); a Worker created in `register()` was patched. Instance-level in the shared module: the connection's commands counted from both routes (and sent, first route); `instrumentPostgres(sql)` there patched the routes' `Query` (a second route's own `postgres()` instance too) and its failed statement arrived. `ioredis,bullmq,postgres` in `serverExternalPackages` (webpack): same prototypes as `register()`, every route command and the statement recorded. `instrumentPg(pg)` in `register()` patched the routes' `pg.Client` with the default list (webpack; marker only). README "Next.js: where to instrument dependencies". **Not run:** a real Postgres, a BullMQ job processed in a route-bundle worker, `--turbopack` with the external list |
| SNK | reported by the SNK integration session on 2026-11-13; **not verified from this repository** | see [SNK integration](#snk-integration) |

## Packages: what is on npm and what is on `main`

<!-- doc-facts:packages -->
| Package | `main` | npm (`latest`, checked 2026-11-13 with `npm view`) |
|---|---|---|
| `@getargus/core` | 0.6.0 | 0.4.0 |
| `@getargus/browser` | 0.6.0 | 0.3.0 |
| `@getargus/node` | 0.6.0 | 0.3.0 |
| `@getargus/react-native` | 0.6.0 | 0.3.0 |
| `@getargus/expo` | 0.6.0 | 0.3.0 |
| `@getargus/build-tools` | 0.6.0 | 0.3.0 |
<!-- /doc-facts:packages -->

* `0.6.0` on `main` is **cut and unpublished**: cut on 2026-11-14 (`7761773`, `docs/releases/releases.json`), the
  first release after core 0.4.0 / the others 0.3.0. **0.5.0 was cut on 2026-11-13 and never published**: 15 SDK
  changes with change records landed after that cut before anything went to npm, so 0.5.0 is skipped (a cut is
  never replaced, `docs/releases/README.md` "A cut that was never published"). The version number 0.5.0 had been
  set in `e77f28b` (2026-11-13 03:01) and 25 commits changed SDK sources after it without a version change, among
  them the opaque BullMQ `execution_id` (`c2b0de6`), request-id stamping of errors (`88dc292`) and the dependency
  spans (`d895b95`); since the first cut the number names exactly one set of sources, CI fails on any later SDK
  source change without a change record, and the publish workflow refuses a tag whose sources differ. What 0.6.0
  contains for someone on 0.3.0 / core 0.4.0: `docs/releases/CHANGELOG.md`, the 0.6.0 **and** the 0.5.0 sections.
* Published `@getargus/react-native` 0.3.0 does not load its optional modules under Metro (native bridge, AppState,
  SQLite queue); the fix is on `main`, guarded by METRO. Apps on 0.3.0 must pass those in by hand.
* `.github/workflows/publish.yml` (tag `sdk-v*`, npm Trusted Publishing) has **never run against npm**
  (`gh run list --workflow publish.yml` is empty): 0.3.0 and 0.4.0 were published by hand. Its scripts
  (`scripts/sdk-release/`: dependency order, skip-if-present, read-back verification, state report, resume,
  release candidate under `next`, promotion to `latest`) ran end to end against a local registry with injected
  failures (CI-packages). The Trusted Publisher entries on npmjs.com are not set up; that and the first real
  publish are the owner's (`docs/releases/PUBLISHING.md`, backlog A10).
* `examples/rn-expo/package.json` still names `^0.1.0`; `scripts/ios-setup-example.sh` replaces those with tarballs
  packed from the checkout, so device runs always use `main`.

## Version support matrix

<!-- doc-facts:pins -->
| Fact the matrix rests on | Value | Source |
|---|---|---|
| Rust toolchain | 1.99.1 | `rust-toolchain.toml`, `ci.yml`, `publish.yml`, `deploy/Dockerfile` |
| CI Node | 24 | `ci.yml` |
| CI Postgres | 18 | `ci.yml` service, `deploy/compose.yaml` |
| Node engines | >=18.17 | `@getargus/node`, `@getargus/build-tools` |
| Next | 15.5.29 | `examples/next-trpc` |
| tRPC | 11.28.0 | `examples/next-trpc`, SDK dev dependencies |
| BullMQ | 6.7.5 | `examples/next-trpc` |
| React Native | 0.86.3 | `examples/rn-expo` |
| Expo peer range | >=57.0.0 <58.0.0 | `@getargus/expo` |
| React Native peer range | >=0.86.0 <0.87.0 | `@getargus/expo` |
<!-- /doc-facts:pins -->

<!-- doc-facts:matrix -->
| Component | Version | Status | Evidence / limit |
|---|---|---|---|
| **Server** | | | |
| PostgreSQL | 18 | Supported | CI-rust, CI-image, STAGING |
| PostgreSQL | 17 and older | Expected, unverified | nothing declares or tests it |
| Server OS / arch | Linux x86_64 (Debian bookworm image) | Supported | CI-image (amd64), CI-rust (ubuntu-24.04, from source) |
| Server OS / arch | Linux arm64 (Debian bookworm image) | Supported | CI-image (arm64 Compose smoke), STAGING (Amazon Linux 2023 host) |
| Server OS / arch | macOS arm64, from source | Development only | every recorded real run used `argus all` on macOS |
| Server OS | Windows | Unsupported | never built |
| Rust (to build the server) | 1.99.1 | Supported | pinned; CI-rust |
| One-command installer `deploy/install.sh` (release bundle) | Ubuntu 24.04, amd64 + arm64 | Partly verified | install, second run, upgrade, failed-upgrade rollback and restore into a separate machine pass on fresh GitHub-hosted VMs (`install-test.yml`, run 43496939271, `docs/evidence/g4-install-2026-11-13/`); Docker was preinstalled and TLS used Caddy's internal CA. Not run on an empty machine (`--install-docker`), with a public certificate, or from a `v*` release (G4 open) |
| **Node / web SDKs** | | | |
| Node | 24 | Supported | CI-js; P1 (Node 24.22) |
| Node | 18.17 – 22 | Expected, unverified | `engines` says `>=18.17`; never run (CI and `publish.yml` use 24) |
| Next.js | 15.5.29, App Router, webpack, `next build` + `next start` | Supported | P1; G8-MATRIX (RSC, SSR, route handler, server action, streaming, error.tsx / global-error.tsx, hydration, chunk load, version skew; source lines resolved in Chromium, Firefox and WebKit) |
| Next.js | 15.5.29, App Router: Turbopack (`next build --turbopack`), `output: 'standalone'` (webpack and Turbopack), `serverExternalPackages` | Supported | G8-MATRIX: every server and browser cell from the real build to the source line; Turbopack names server and browser frames from the Turbopack root (the repository root in a monorepo: `examples/next-matrix/lib/…`) |
| Next.js | 15.5, other patches, Turbopack or `output: 'standalone'` | Expected, unverified | inside the range; G8-MATRIX ran 15.5.29 only |
| Next.js | 15.4 | Expected, unverified | upload hook checked to exist in the package, not run (BUILD) |
| Next.js | below 15.4 | Limited | no upload hook: warning, manual `argus-build upload next` (build-tools README) |
| Next.js | 16 | Unverified | never run (BUILD) |
| Next.js | 15.5.29 Edge runtime (pages and route handlers), self-hosted (`next start`, standalone) | Supported | G8-MATRIX: errors resolved to the source line; no process / file-system capture on Edge, reported in `sdk.health` capabilities; an Edge route handler's error reaches the Node hook (`runtime: nodejs`). Vercel's Edge never run |
| Next.js | Pages Router, `next dev` | Unverified | unit tests only (CI-js) |
| React (browser SDK) | 19.3.1 | Supported | P1; CI-js (dev dependency `^19`) |
| React (browser SDK) | 18 | Expected, unverified | peer range `>=18`; never run |
| Browser | Chrome / Chromium (headless, macOS): Chromium 156 (Playwright 1.64.1) | Supported | P1; G8-MATRIX (capture, keepalive and beacon on unload, storage blocked, offline, CSP, Web Vitals on / off) |
| Browser | Firefox 157, WebKit 27.2 (Playwright 1.64.1, headless, macOS) | Supported | G8-MATRIX: same cells as Chromium; delivery when the page goes away 100 repetitions per cell with none lost |
| Browser | Safari, mobile browsers | Unverified | never run; Playwright WebKit is not Safari |
| tRPC | 11.28.0 | Supported | P1 (HTTP batch included); G9-LOAD (real server and clients, 256 concurrent HTTP batches, every stored event and causal link checked); CI-js (`trpc.real.test.ts`: retry, abort, timeout, connection loss, non-JSON body, SSE subscription) |
| tRPC | other | Unverified | no peer range declared |
| tRPC subscriptions (SSE, WebSocket) | 11 | Unsupported | no span or lifecycle; an error tRPC reports through `onError` is still captured (SSE tested, WebSocket not) — ADR 0025 |
| BullMQ | 6.7.5 | Supported | P1 (attempts, worker); G10-MATRIX (faults: retries, stalled, Redis outage, schedulers, SIGTERM) |
| BullMQ | 5.76.9 | Supported | G10-MATRIX (the version SNK runs) |
| BullMQ | other | Unverified | no peer range declared |
| `pg` | 8.23.1 | Supported | P1; real-driver SDK test runs locally only (skipped in CI-js) |
| `ioredis` | 5.11.1 | Supported | P1; real-driver SDK test runs locally only (skipped in CI-js) |
| `postgres` (porsager, postgres.js) | 3.4.9 | Supported | G10: real-driver SDK test (local; skipped in CI-js), G10-MATRIX |
| Drizzle ORM over postgres.js | 0.45.2 | Supported | G10: real-driver SDK test (local; skipped in CI-js), G10-MATRIX; over `pg` never run |
| `pg-native`, `pg-cursor`, postgres.js `.cursor()` / `.forEach()` / streams, Prisma, Redis Cluster | — | Unsupported | not instrumented or never tried (ADR 0016, ADR 0024) |
| **Mobile SDKs** | | | |
| Expo SDK | 57 | Supported | IOS-SIM, AND-EMU, AND-PHYS (example pins `~57.0.0`, installed without a lockfile: exact patch not recorded) |
| Expo SDK | 56 or 58 | Unsupported | outside `@getargus/expo` peer range |
| React Native | 0.86.3, New Architecture | Supported | IOS-SIM, AND-EMU, AND-PHYS |
| React Native | 0.86.x, other patch | Expected, unverified | inside the `@getargus/expo` peer range; never run |
| React Native | outside 0.86 | Unsupported | outside `@getargus/expo` peer range (`@getargus/react-native` itself declares no React Native range) |
| Hermes | as bundled with RN 0.86.3 | Supported | bytecode offset + composed map resolved to `App.tsx` lines (IOS-SIM, AND-EMU) |
| JavaScriptCore | — | Unverified | never built |
| Metro | as bundled with Expo SDK 57 | Supported | METRO (packed tarball, both platforms); CI-packages (installed from a registry, both platforms, every push) |
| EAS Update | — | Supported on Android | OTA (`eas-ota-test.sh`, Android emulator); iOS through EAS never run |
| iOS | 26.4 simulator | Supported | IOS-SIM, OTA, CORE-DEV, REC-DEV |
| iOS | physical iPhone, any version | Unverified | never run (no device; STATUS "P0-B") |
| iOS | 16.4 – 26.3 | Expected, unverified | podspec minimum 16.4; never run |
| Android | 14 / API 34 emulator | Supported | AND-EMU, OTA, ACK-DEV, CORE-DEV, REC-DEV |
| Android | 12 / API 31, physical General Mobile G510 | Supported | G6-PHYS (2026-11-14): G6 crash matrix both builds (core off / on) on the phone, `sigkill` not run (no root); full-stack matrix FULLSTACK-DEV; earlier AND-PHYS at `b8cad8e` |
| Android | 10 / API 29 emulator | Supported | AND-EMU (`b8cad8e`); no tombstone and no OS exit reason on this version, by design |
| Android | API 24 – 28, 30, 32, 33, 35+ | Expected, unverified | `minSdk` 24 (Expo SDK 57); never run. README's API 30 row (exit info only) is unverified |
| Android | other vendors (Samsung, Xiaomi, Huawei …) | Unverified | SNK reports a Samsung Galaxy S21 FE Debug build that starts without crashing; delivery from it to Argus not verified |
| Expo Go / web target | — | Unverified | native module should report unavailable; device checklist item never run |

Rows by status: 26 "Supported", 8 "Expected, unverified", 1 "Development only", 5 "Unsupported", 1 "Partly verified", 1 "Limited", 9 "Unverified", 1 "Supported on Android". As `argus-build discover` reports them: 27 supported, 20 expected-unverified, 5 unsupported.
<!-- /doc-facts:matrix -->

## Protocol compatibility

Which SDK versions a server accepts. Every SDK and the server speak wire protocol v1 (`schema_version` 1,
`docs/protocol/wire-v1.md`); the server stores fields it does not know, so additions inside v1 are compatible in
both directions, and only reading the new data needs a newer server. "main" is the server built from the same
commit as this page. Rows with a recorded fixture are posted to the server by `crates/e2e/tests/wire_compat.rs` (CI-rust, every
push; the test is new: it passed once locally on 2026-11-14 with every recorded row and has not run in CI yet); the table is generated from the same data, `fixtures/wire-compat/compat.json`.

<!-- doc-facts:compat -->
| SDK | Version | Server | Status | Evidence / limit |
|---|---|---|---|---|
| `@getargus/node` | 0.3.0 | main | Expected, unverified | batches recorded from the npm package; `e2e wire_compat.rs` (`recorded_batches_of_every_listed_sdk_version_are_accepted_and_stored`) posts them; added 2026-11-14, passed locally once (2026-11-14, macOS, Postgres 18, all recorded rows): Supported once CI-rust passes it |
| `@getargus/react-native` | 0.3.0 | main | Expected, unverified | batches recorded from the npm package (JS SDK under Node, in-memory queue). Same test, same state. Native crash fragments of `@getargus/expo` 0.3.0 not recorded |
| `@getargus/browser` | 0.3.0 | main | Expected, unverified | same `@getargus/core` 0.3.0 envelope as the two rows above; no batch of it recorded (needs a DOM) |
| `@getargus/expo` | 0.3.0 | main | Expected, unverified | crash report fragments travel inside the React Native SDK's batches (wire-v1 §5); none recorded from 0.3.0 |
| `@getargus/node` | 0.5.0 | main | Supported | 0.5.0 was cut on 2026-11-13 and never published (skipped for 0.6.0): what `main` sent at that cut; batches recorded from the packed tarball installed from a registry; `e2e wire_compat.rs` (not run yet); P1, SETUP |
| `@getargus/react-native` | 0.5.0 | main | Supported | 0.5.0 was cut on 2026-11-13 and never published (skipped for 0.6.0): what `main` sent at that cut; batches recorded from the packed tarball; `e2e wire_compat.rs` (not run yet); IOS-SIM, AND-EMU (examples/rn-expo with tarballs of `main`) |
| `@getargus/browser` | 0.5.0 | main | Supported | 0.5.0 was cut on 2026-11-13 and never published (skipped for 0.6.0): what `main` sent at that cut; P1, SETUP: packed SDK in real Chrome against the server of the same commit |
| `@getargus/node` | 0.6.0 | main | Expected, unverified | batches recorded from the packed 0.6.0 tarball (cut `7761773`); `e2e wire_compat.rs`; passed locally 2026-11-14 (macOS, Postgres 18) with every other recorded row: Supported once CI-rust passes it |
| `@getargus/react-native` | 0.6.0 | main | Expected, unverified | batches recorded from the packed 0.6.0 tarball (JS SDK under Node, in-memory queue); `e2e wire_compat.rs`; passed locally 2026-11-14 (macOS, Postgres 18) with every other recorded row: Supported once CI-rust passes it |
| `@getargus/browser` | 0.6.0 | main | Expected, unverified | same `@getargus/core` 0.6.0 envelope as the two rows above; no batch of it recorded (needs a DOM) |
| all six | 0.6.0 | older than main (e.g. STAGING at `8f118c8`) | Expected, unverified | every wire change of 0.6.0 (its CHANGELOG section and the unpublished 0.5.0 section) is additive inside `schema_version` 1 and the server stores unknown fields (`crates/domain/src/wire.rs`); never run against an older server binary. Read sides of the new fields (flight recorder, flags, dependency spans, operation markers, tRPC `batch_index` / `procedure_path`) need `main` |
| any | envelope `schema_version` other than 1 | any | Unsupported | the server answers 400 for the whole batch (wire-v1 §7); `e2e product.rs` (`hostile_and_malformed_input_is_bounded_per_event`) |
<!-- /doc-facts:compat -->

The server has no release of its own yet (no `v*` tag, G4), so "older server" means an older `main` commit.

## Feature status on five rungs

"virtual" = simulator / emulator. Rung 2 names the test file; every one of them runs in CI-rust or CI-js unless
the cell says otherwise.

| Feature | 1. Implemented | 2. Automated tests (CI) | 3. Real framework build | 4. Device | 5. Production |
|---|---|---|---|---|---|
| Ingest, per-event ACK, dedup, quota answers | `crates/server` | `e2e p0a.rs`, `product.rs`, `quota.rs` | P1, IOS-SIM, AND-EMU | virtual + physical (AND-PHYS) | no — STAGING receives SNK dev workers (≈ 8 events / h, STATUS 2026-11-12) |
| Artifact upload, exact-build match, reprocess when the artifact comes late | `crates/server`, `crates/worker` | `e2e p0a.rs` (`js_event_before_artifact_then_reprocess`), `e2e symbolication.rs` (`a_crash_before_its_dsym_is_reresolved_once_when_the_dsym_arrives`: one job per waiting event, a second finalize queues none; verified native bytes reused) | P1, BUILD, G7-SYMBOLS (real OTA event re-resolved after a late upload) | virtual (IOS-SIM, AND-EMU) | no |
| Mobile symbols uploaded by the build itself (Xcode phase, Gradle task, `eas-build-on-success`, `argus-build eas-update`), warn / fail policy | `packages/expo-observability/plugin`, `android/argus.gradle`, `packages/build-tools/src/mobile.ts` | `packages/build-tools/test/mobile.test.ts`, `mobile-discover.test.ts`, `packages/expo-observability/plugin/__tests__` | G7-SYMBOLS (iOS simulator + Android emulator Release builds, local EAS hook run, local OTA) | virtual | no — **EAS Build / EAS Update with the hooks never run**; SNK not migrated |
| Artifact diagnosis report (identities looked up, found, rejected and why, fix) | `crates/server/src/symbolication_report.rs`, MCP get_symbolication_report, `argus-build verify --event` | `e2e symbolication.rs` (every reason except too_large, unsupported, blob_missing, file_not_in_set, not_ready), `server symbolication_report::tests` | G7-SYMBOLS (real `not_uploaded` → `resolved`) | virtual | no |
| JS source maps (web, Node) | `crates/symbolication` | `crates/symbolication` tests + `fixtures/` | P1 (webpack); G8-MATRIX (webpack, Turbopack, standalone, Edge; Chromium, Firefox and WebKit stacks) | n/a | no |
| Hermes bytecode + composed map | same | `e2e symbolication.rs` with `fixtures/hermes` (real emulator stacks of two OTA updates: the same bytecode offset resolves to line 95 / 100 by its own set only) | IOS-SIM, AND-EMU, G7-SYMBOLS | virtual + physical (AND-PHYS) | no |
| iOS native crash (KSCrash + dSYM) | `packages/expo-observability/ios` | server side: `e2e p0a.rs` (`kscrash_report_resolves_with_exact_dsym_including_inlines`, `wrong_or_missing_dsym_never_yields_source_lines`), `e2e symbolication.rs` (`a_crash_of_another_build_names_the_uploaded_dsym_as_a_rejected_candidate`); Swift tests ran once outside the repo, not in CI (expo README) | IOS-SIM | virtual only | no |
| Android Java / Kotlin crash + R8 retrace | `packages/expo-observability/android` | server side: `e2e p0a.rs` (`android_r8_mapping_resolves_inline_frames`); Kotlin JUnit ran once outside the repo, not in CI | AND-EMU (equal to Google `retrace`) | virtual + physical (AND-PHYS) | no |
| Android native crash (OS tombstone, API 31+) | same + `crates/symbolication` | `crates/symbolication` tests | AND-EMU | virtual (API 34) + physical (API 31) | no |
| Exit info / OS kill / force-stop not counted as crash | same | `e2e p0a.rs` (`exit_info_…`), `crates/symbolication` report tests (`exit_kind`, `evidence`, `stack_unavailable` on every exit) | AND-EMU, G6-MATRIX (Android: ANR → `anr` with the OS thread dump, SIGKILL → `observation`, force-stop / `exit(0)` / reinstall not reported, Java OOM a crash; iOS: none of these is a crash, OOM / watchdog / SIGKILL `not_supported`) | virtual + physical (G6-PHYS: G510, Android 12) | no |
| Fatal JS error counted once (native wrapper suppressed) | worker | `e2e p0a.rs` (`native_wrapper_of_a_fatal_js_error_…`: the JS error arriving after the wrapper now demotes it without a manual reprocess) | IOS-SIM, AND-EMU, G6-MATRIX (js_fatal, every configuration) | virtual + physical Android (G6-PHYS) | no |
| Offline crash → relaunch × 3 → one occurrence; app killed during the upload; flaky network | SDK + worker | client: `packages/sdk-react-native/test`; server dedup of resent ids: `e2e p0a.rs` | G6-MATRIX (cells offline_relaunch, kill_during_send, flaky: iOS + Android, SQLite / MMKV / Rust core) | virtual + physical Android (G6-PHYS) | no |
| ACK lost after commit → resend → `duplicate`, nothing re-sent after the ACK | SDK + server | `e2e p0a.rs` (`ack_loss_retry_creates_one_occurrence`), `packages/sdk-core/test/delivery.test.ts` (copy re-spooled during the upload) | ACK-DEV, G6-MATRIX (ack_loss: iOS + Android, every storage) | virtual + physical Android (G6-PHYS) | no |
| OTA bundles and rollback resolve with their own map | build-tools + worker | `e2e symbolication.rs` (`hermes_ota_updates_on_one_native_build_each_resolve_with_their_own_map`, `java_frames_of_an_ota_resolve_through_the_parent_build_or_say_no_mapping`) | OTA (local server, both platforms; real EAS, Android), G7-SYMBOLS (`eas-update --no-publish`, Android) | virtual | no |
| Pre-JS crash / logout keeps the crashed run's identity | expo module | `packages/sdk-react-native/test` (pure logic; torn write only there) | IOS-SIM, G6-MATRIX (prejs, op_logout: user switch between crash and upload, logout_crash: a crash after logout belongs to nobody) | virtual + physical Android (G6-PHYS) | no |
| RN persistent queue: SQLite | `@getargus/react-native` | `packages/sdk-react-native/test` | IOS-SIM, AND-EMU, METRO | virtual | no — SNK runs with `persist: false` (SNK) |
| RN persistent queue: MMKV | same | unit tests | G6-MATRIX (mmkv-hook: real react-native-mmkv 4.3.2) | virtual + physical Android (G6-PHYS) | no |
| Consent (`init({ consent })`, `setConsent`): JS events dropped, queue cleared, native reports of a withheld run deleted unsent (drain and Rust core before-JS path) | `@getargus/core`, `@getargus/react-native`, `@getargus/expo` | `packages/sdk-react-native/test/consent.test.ts` | G6-MATRIX (consent_withheld, consent_regranted, consent_prejs, consent_withdraw_crash; core off and on) | virtual + physical Android (G6-PHYS) | no |
| Queue file corrupt / disk full | same | `packages/sdk-react-native/test` (torn / corrupt entries) | G6-MATRIX (corrupt_queue, corrupt_reports, full_disk: deterministic faults — file overwritten in place, SQLite `max_page_count`, an MMKV that throws) | virtual + physical Android (G6-PHYS) | no |
| Rust mobile core (opt-in `rustCore: true`) | `crates/mobile-core` | `cargo test` + `fixtures/conformance` (both sides), CI-core build | IOS-SIM, AND-EMU with core on, G6-MATRIX (core-nohook, core-hook, core-native: reports queued natively before JS) | virtual (CORE-DEV, G6-MATRIX) + physical Android (G6-PHYS, core on) | no |
| Mobile vitals (cold start, transition, JS stall) | `@getargus/react-native` | `packages/sdk-react-native/test`, `e2e product.rs` (`mobile_vitals_p75_per_platform_and_route_is_queryable_and_tenant_scoped`) | example Release builds (react-native README "Mobile vitals") | virtual | no |
| Browser capture: uncaught, rejection, React boundary | `@getargus/browser` | `packages/sdk-browser/test` | P1 (real Chrome, deployed build's own map); G8-MATRIX (Chromium, Firefox, WebKit; error.tsx / global-error.tsx counted once; a server digest seen in the browser is not a second issue) | n/a | no |
| Browser queue (IndexedDB), reload, storage denied, beacon | same | `packages/sdk-browser/test` (happy-dom, fake-indexeddb) | `pagehide` delivery in real Chrome (p2.5 C1); G8-MATRIX: navigate away, tab close, the whole browser quitting, sendBeacon fallback (each 100 repetitions per engine, 0 lost, each stored once although most reached the server twice), offline then the next visit from storage (30 repetitions), storage blocked (init script), offline — Chromium, Firefox, WebKit | n/a | no |
| Runtime browser DSN (`ARGUS_BROWSER_DSN`) | `@getargus/node/next`, `@getargus/browser/next` | CI-js | P1 (build has no DSN, asserted) | n/a | no |
| Next.js server capture (SSR, RSC, route, action) | `@getargus/node` | `packages/sdk-node/test` | P1; G8-MATRIX (also streaming, Edge page and route handler, standalone, Turbopack, `serverExternalPackages`) | n/a | no |
| tRPC (HTTP batch, expected 4xx = warning) | `@getargus/node`, `@getargus/browser` | CI-js | P1 | n/a | no |
| BullMQ attempts, opaque `execution_id`; every worker in one line (`instrumentBullmq`), no listener added, control-flow errors not failures | `@getargus/node` | CI-js (`integrations.test.ts`, structural fakes) | P1; G10-MATRIX (BullMQ 5.76.9 + 6.7.5: retries, exhaustion, unrecoverable, delayed, stalled after SIGKILL, stall limit, Redis outage with / without an app error listener, SIGTERM, manual retry; application behaviour identical to a run without Argus; chain read back from a real server) | n/a | no — SNK workers send from dev only and do not use the integration yet (SNK) |
| Node fatal: exit code kept, drained on next start; `--unhandled-rejections` modes; signals | `@getargus/node` | CI-js (`process.test.ts`: uncaught, throw / strict / warn / none / warn-with-error-code, SIGTERM / SIGINT / SIGHUP with and without an app handler, serverless flush bounds, unwritable spool) | P1 (exit code 1 asserted); G10-MATRIX (SIGKILL, SIGTERM graceful / default) | n/a | no |
| tRPC: a span, context, user and error per call of an HTTP batch; `classify` (error / expected / ignore); one event per thrown error across middleware, `onError`, Next hook and app capture | `@getargus/node` | `packages/sdk-node/test/trpc.real.test.ts` (real tRPC 11.28: 16 users × 5 concurrent batches, every event against its call; retry, abort, timeout, connection loss, non-JSON body, SSE subscription, errors before any procedure), `integrations.test.ts` | P1, G9-LOAD | n/a | no |
| tRPC: the client error names its call (`procedure_path`) and is linked to that call's backend failure only (rules procedure_call, procedure_call_ambiguous) | `@getargus/core`, browser, react-native, node; `crates/analysis` | `packages/sdk-browser/test/request-link.test.ts`, `crates/analysis/src/causal/graph/tests.rs`, `e2e causal.rs` (`each_call_of_a_trpc_batch_takes_only_its_own_backend_failure_as_cause`) | G9-LOAD | n/a | no |
| BullMQ attempts, opaque `execution_id` | `@getargus/node` | CI-js (structural fakes) | P1 | n/a | no — SNK workers use it from dev only (SNK) |
| Node fatal: exit code kept, drained on next start | `@getargus/node` | CI-js | P1 (exit code 1 asserted) | n/a | no |
| Web Vitals | `@getargus/browser` | CI-js, `e2e product.rs` (`web_vitals_p75_per_route_is_queryable_and_tenant_scoped`) | P1 (`p1-drive-vitals.mjs`, values equal Chrome's own entries); G8-MATRIX `behaviour`: with the SDK on, the app's own PerformanceObserver, `onerror`, rejection events, fetch results, click → frame and client navigation timing equal the SDK-off run in three engines | n/a | no |
| Grouping, issues, query API, sessions, traces | server, worker | `e2e product.rs` | P1 | virtual | no — STAGING holds 5 issues (SNK) |
| Tenant isolation (API + row level security) | storage | `e2e product.rs` (`tenant_isolation_holds_at_api_and_database_level`) and one test per feature (README) | n/a | n/a | no |
| PII scrubbing | `crates/domain`, SDK core | `domain::scrub` tests, `e2e product.rs`, `fixtures/conformance` | P1 (stored data dumped and searched for the literals, F11) | virtual (CORE-DEV: scrubbed in the queue) | no |
| Subject deletion + late offline upload | storage | `e2e product.rs` (`subject_deletion_removes_data_and_blocks_late_uploads`) | n/a | n/a | no |
| Release regressions, impact, fix verification | server, worker | `e2e insight.rs` | never | n/a | no |
| Worker reliability: lanes, immediate pickup, kill / restart / shutdown / lease takeover / database outage, dead letters + re-run, lost-ACK duplicates at the quota boundary (ADR 0019) | `crates/worker`, `crates/storage-postgres/src/jobs.rs`, `crates/server/src/{ingest,quota,jobs}.rs` | `e2e reliability.rs` (`sigkill_mid_job_applies_the_event_exactly_once_after_restart`, `stuck_error_processing_does_not_starve_event_processing`, `a_database_outage_during_processing_and_ingest_loses_and_doubles_nothing`, `lost_ack_duplicates_at_the_quota_boundary_use_no_quota_and_are_not_counted_as_dropped`; real worker processes, SIGKILL / SIGTERM) | BIN only (debug build, local Postgres 18, STATUS "G11") | n/a | no — not deployed; one server process everywhere (quota per process) |
| Security and privacy verification (G17): isolation of every route / MCP tool / table / worker path (inventory enumerated, superuser and plain schema owner), scrubbing on every output, deletion incl. races and restore, key expiry / rotation / immediate revocation, audit of operator and upload actions, ingest limits (`docs/security.md`, ADR 0021) | `crates/e2e/tests/security_*.rs`, `crates/server/src/auth.rs`, `crates/storage-postgres/src/auth.rs`, migration 0021 | `e2e security_isolation.rs`, `security_scrub.rs`, `security_deletion.rs`, `security_keys.rs`, `security_abuse.rs`; `worker alert::tests` (webhook targets); scrubbing scope: G17-SCRUB-SCOPE | n/a (local Postgres 18, 2026-11-14, not yet in a CI run) | n/a | no — open: alert amplification from a public key, issue-level text after deletion, no memory limit / storage quota for artifacts (`docs/security.md` "Known gaps") |
| Business flows and performance regressions | worker, storage | `e2e flows.rs`, `migrate.rs` | never | n/a | no — STAGING `/flows` returns 5 flows from SNK dev traffic (SNK) |
| Causal graph | server, worker | `e2e causal.rs`, `evidence_limits.rs` (late evidence, clocks days apart, parallel operations) | P1 (browser error → request → server → `proven`) | never on RN (XHR fake only) | no |
| Suspect commits and code owners | build-tools, server | `e2e commits.rs`, `packages/build-tools/test/commits.test.ts` | two real `next build`s (STATUS "F2") | n/a | no |
| Dependency context (pg, postgres.js, Redis, HTTP); Drizzle / class-22 messages withheld | `@getargus/node/{pg,postgres,redis,http}`, server | `e2e dependencies.rs`; `driver-errors.test.ts`; real-driver SDK tests (pg, postgres.js + Drizzle 0.45.2, ioredis) local only | P1 (real `statement_timeout`, F11); G10-MATRIX (statement timeout through Drizzle on postgres.js and Redis WRONGTYPE inside a job, on the causal path of the attempt's error on a real server) | n/a | no |
| Dependency error-rate / p95 alert and inspection view | server, worker, dashboard (ADR 0024 §6, migration 0022) | `e2e dependency_alerts.rs`, `analysis dependencies::alert` tests, `security_isolation.rs`, `security_scrub.rs`, `apps/dashboard/src/test/dependencies.test.tsx` | statistics shaped like the SDK's in e2e only; never from a live SDK run | n/a | no |
| Flight recorder | SDKs, server | `e2e recorder.rs`, SDK tests | P1 (Chrome, reload) | virtual (REC-DEV, native crash) | no |
| Feature flag correlation | SDKs, server | `e2e flags.rs`, `packages/sdk-core/test/flags.test.ts` | P1 (one session: `insufficient_data` only) | virtual (REC-DEV) | no |
| Coverage score | server | `e2e coverage.rs`, `evidence_limits.rs`, `coverage_calibration.rs` (G12-CALIBRATION, G12-LIMITS) | BIN only (synthetic session); calibrated on recorded SDK batches | n/a | no |
| Reproduction recipe | server, CLI | `e2e repro.rs` | BIN only; never followed by a person or an agent | n/a | no |
| Handoff document | server | `e2e handoff.rs` | never | n/a | no |
| Fix runner | `crates/fix-runner` | `crates/fix-runner/tests/runner.rs` (CI on Linux; whether the OS-sandbox test used `bwrap` or skipped itself is not visible in the CI log) | real Claude Code twice in a toy repository; `gh` and a real remote never (backlog B3) | n/a | no |
| Triage agent | `crates/server/src/triage` | `e2e triage.rs` with a fake provider | never against the real provider (no key) | n/a | no |
| MCP server (read-only) | `crates/mcp` | `crates/mcp` tests | real `argus mcp` over stdio (BIN) | n/a | no |
| Remote MCP endpoint `/mcp` + OAuth 2.1 server (ADR 0018) | `crates/server/src/mcp`, `crates/mcp` | `e2e remote_mcp.rs` (real rmcp client over HTTP; OAuth flow driven through the server-rendered pages), `server mcp::oauth::tests` | **never with a real hosted client**: claude.ai and Claude Code have not connected to it, and no browser has run the sign-in / consent pages (the tests post the forms with the headers a browser sends) | n/a | no — not deployed (`ARGUS_MCP_REMOTE` off everywhere) |
| Alerts: webhook, Slack, e-mail | worker | `e2e alert_channels.rs`, `product.rs` (local fake Slack, local SMTP sink) | real Slack and real SMTP never (p2.5 C3) | n/a | no |
| Scheduled-job monitors | worker, `@getargus/node` | `e2e monitors.rs` | G10-MATRIX (job scheduler every 1 s, overlapping runs keep their ids; on a real server: ok → worker stops → missed → back → ok). Timeout (`max_runtime`) with a real BullMQ job never | n/a | no |
| Quotas and server-side sampling | server | `e2e quota.rs` | n/a | n/a | no — SNK quotas configured on STAGING (backlog A3) |
| Dashboard | `apps/dashboard` | `apps/dashboard` tests (mock server; G15 screens against recorded real answers, `src/test/g15.test.tsx`), `e2e product.rs` (`dashboard_login_cookie_and_csrf`), `e2e dashboard_g15.rs` (alert test message, project alarms) | G15-DASHBOARD (real server + browser, local) | n/a | no — never on staging or production |
| Docker image + Compose profile | `deploy/` | CI-image (amd64 + arm64) | n/a | n/a | STAGING runs it (not production traffic) |
| Backup and restore drill | `deploy/backup.sh`, `deploy/restore-drill.sh`, `deploy/aws/backup.sh` | none | n/a | n/a | `deploy/aws/backup.sh` runs a drill at setup (`bb0c1b3`), but no drill result is recorded anywhere |
| SDK packages as published artefacts (exports, types, Metro, Rust core slices, size) | `scripts/sdk-release/` | CI-packages | CI-packages: `expo export` of `examples/rn-expo` installed from a registry; never from npm itself | n/a | no — nothing published since 0.3.0 / core 0.4.0 |
| Publish flow (order, resume, candidate, promotion) | `scripts/sdk-release/publish.mjs`, `publish.yml` | CI-packages (`test-publish-flow.mjs`, local registry) | **never against npm** (owner: Trusted Publisher + first tag) | n/a | no |
| `argus-build init` | `packages/build-tools/src/init.ts` | CI-js | real `next build` of the generated files; first event to a real server never (p2.5 A4); superseded by `setup` | n/a | no |
| `argus-build discover / setup / verify` | `packages/build-tools/src/setup/` | `packages/build-tools/test/setup.test.ts` (config shapes, idempotency, undo, write boundary, discovery counts), `discover-findings.test.ts` (Node middleware and the build's Edge manifest, a tRPC onError that calls the SDK's, a worker image's final stage, data clients instrumented where they are created) | SETUP: clean Next + tRPC + BullMQ app to errors resolved to `server/offer.ts`, `app/argus-verify/*` and `worker/mail.ts` lines, browser → server trace joined; SETUP-EXPO: up to `expo export` + upload dry run. Discovery run read-only on the SNK monorepo (hand-checked); re-run 2026-11-14 after the SNK findings: web / admin / ajans have no `next:edge` (Node middleware), their tRPC onError is `argus`, the workers' artifact upload is not needed (the Dockerfile's final stage runs tsx), `doctor` exits 0 (was 1 on `next:edge`) | Expo: never (no native build of a set-up app) | no |
| Integration diagnosis: `argus-build doctor`, `GET …/diagnose` / `argus diagnose` / MCP `diagnose_integration`, SDK `getDiagnostics()` | `packages/build-tools/src/setup/doctor.ts`, `crates/server/src/diagnose/`, `packages/sdk-core/src/diagnostics.ts` (ADR 0022) | `e2e diagnose.rs` (8 tests: unknown event, revoked key, wrong key kind, probe not counted, quota, sampled, duplicate, validation, worker stopped, dead letter, resolved issue + 3 h clock skew, missing artifact via the artifact report, trace stripped for errors and failed requests, SDK self-reports), `server diagnose::tests`, `ledger::tests`, `packages/build-tools/test/doctor.test.ts` (wrong host, wrong key kind, revoked key, CORS, CSP, DSN missing at runtime, RN native module / queue from a file, static, CLI and JSON), `packages/{sdk-core,sdk-browser,sdk-react-native}/test/diagnostics.test.ts` | G5-DOCTOR | React Native: `expo export` only, no device | no |

## SNK integration

SNK (saatinekadar) is the first real user. Everything in this section except the repository references is
**reported by the integration session (2026-11-13) and was not verified from this repository**.

| Part | State | Delivery to Argus verified? |
|---|---|---|
| Workers (Node, BullMQ) | SNK #923 merged, running on SNK **dev** with `ARGUS_DSN` (backlog A4) | yes, from dev: STAGING measured 20 events in 2.5 h (STATUS 2026-11-12) |
| Web (browser + Next server) | not connected; its PR (#924) waits for the first npm release after 0.3.0 (now 0.6.0: 0.5.0 was skipped) | no |
| Mobile | SNK #932 merged to SNK `main` (merge `3cc2205d`); server parts live in SNK production. The app has run only as local Debug builds: iOS Simulator (iPhone 17 Pro, iOS 26.4), Android emulator (API 34), one Samsung Galaxy S21 FE. No store or TestFlight build contains it | **iOS Simulator: yes** — a deliberate unhandled rejection became an issue (platform `ios`, release `com.saatinekadar.app@1.0.0+1`, environment `development`) within about 2 s. **Android: no** — no `android` platform issue has arrived |
| Mobile SDK wiring | works around the published 0.3.0 Metro defect by passing the native module, AppState and platform directly, with `persist: false`: the persistent queue is **not** in use | — |
| Admin, agency apps | not started (backlog A5) | no |
| SNK production | no SNK production process has an Argus DSN (backlog A8) | no |
| Argus staging | runs `main` at `8f118c8` (deployed 2026-11-13); `/flows` answers with 5 flows, 5 issues in total | — |

### SNK integration findings fixed on the SDK side (2026-11-14)

From the first real integration (SNK monorepo) and the real-phone full-stack run. Each line: the test that
fails on the code before the fix; run locally on macOS, Node 24, Postgres 18 on a private port.

| Finding | Fixed in | Test (real libraries where named) | Not run |
|---|---|---|---|
| Bind values through a wrapper that copies the Drizzle message (tRPC `getTRPCErrorFromUnknown`), class-22 texts | core `normalizeException` (chain-wide), node `driver-errors.ts` (text shapes) | `sdk-core misc.test.ts` "a wrapper that copies…", `sdk-node driver-errors.test.ts`, `dependencies.real.test.ts` "a Drizzle class-22 failure wrapped by tRPC" (real postgres.js + Drizzle 0.45 + tRPC 11.28) | `security_scrub.rs` not extended: the server scrubber does not promise to recognise bind values, the guarantee is the SDK's |
| ZodError issue JSON as the tRPC message, title `TRPCError: [` | node `validation-errors.ts`, `trpc.ts` | `validation-errors.test.ts` (real Zod 4.6 + tRPC 11.28; Zod 3 by shape) | Zod 3 library itself not installed |
| Client `TRPCClientError`: server text in the message, every procedure one issue | core `trpc-client.ts` | `sdk-core misc.test.ts` "tRPC client errors", `trpc.real.test.ts` "client errors: …" (real @trpc/client) | on a phone (RN uses the same core) |
| `dep_http_reset`: error from a reset outgoing call without its parent span | core request link `parent_span_id`, node `http-client.ts` | `dependencies.real.test.ts` "a connection reset: …" (real sockets, `resetAndDestroy`, fetch and `http.request`) | the full-stack scenario on the phone |
| Opaque tokens as outgoing routes, no route hook | node `isOpaqueSegment`, `route` option | `http-route.test.ts` (real-looking paths, 20 000-token miss rates), `dependencies.real.test.ts` "a push endpoint token…" | browser / RN network routes (core `normalizePath`, mirrored in Rust: unchanged) |
| tRPC `attributes` cannot see the error; no volume control for `expected` | node `trpc.ts` | `validation-errors.test.ts` "attributes is called again…", "expectedPerMinute…" | — |
| `mobileVitals` on by default with unmeasured device cost | react-native default off | `vitals.test.ts` "mobileVitals left out…" | device cost still unmeasured |
| RN `delivery_fetch_failed` text about CORS / CSP | core `diagnostics.ts` | `sdk-core diagnostics.test.ts` "a fetch failure on a phone…" | — |

## Facts the drift check enforces

<!-- doc-facts:counts -->
| Fact | Value | Source |
|---|---|---|
| MCP tools | 23 | `#[tool]` in `crates/mcp/src/lib.rs` |
| Triage lookups | 11 | `tool_specs()` in `crates/server/src/triage/evidence.rs` |
| Triage `PROMPT_VERSION` | 7 | `crates/server/src/triage/mod.rs` |
| Migrations embedded | 25 | `crates/storage-postgres/migrations` (there is no 0013) |
| Highest migration | 26 | same; server, worker, `doctor` and `/ready` compare the applied set and checksums with the embedded set (ADR 0017, 0019); 0020 is ingest diagnosis (ADR 0022), 0021 the key lifecycle (ADR 0021), 0022 dependency alerts (ADR 0024), 0023 job metrics (ADR 0027), 0024 alert test messages (ADR 0028), 0025 settings history and late causal evidence (ADR 0029), 0026 verdict candidates (ADR 0030) |
<!-- /doc-facts:counts -->

`scripts/doc_facts_check.py` (run by `ci.yml` job `js`) fails when:

* a value in the three `doc-facts` tables above differs from the code (package versions on `main`, the pins of the
  matrix, the counts);
* the version support matrix differs from `packages/build-tools/src/setup/support-matrix.json`, the data
  `argus-build discover` classifies detected versions with (`--print-matrix` prints the table to paste);
* the protocol compatibility table differs from `fixtures/wire-compat/compat.json`, a row names a fixture that
  does not exist or was recorded from another SDK version, or a row with a fixture is not "Supported"
  (`--print-compat` prints the table);
* the README's MCP tool count or tool list, its count of triage lookups, or its "`main` is x.y.z" differs from the
  code;
* an SDK's in-code version (`SDK_VERSION`, `CORE_SDK_VERSION`, the Edge `sdk.version`) differs from its
  `package.json`;
* the Rust toolchain differs between `rust-toolchain.toml`, `ci.yml`, `publish.yml` and `deploy/Dockerfile`;
* `crates/storage-postgres/src/migrate.rs` does not embed exactly the files in `migrations/`;
* an end-to-end test cited by name in the README (`<module>::<test>`) or in a row of this page (`e2e <file>.rs` with
  the test names in the same row) does not exist.

`--npm` additionally compares the npm column with `npm view` (network; not in CI). Not checked, by design: test
counts (they change with every feature and are recorded per run, with the run id), dated run records in
`docs/STATUS.md` and the backlog (history), and prose claims such as "verified on a device" (no mechanical source
of truth: the run scripts are manual).

## Corrections (2026-11-13)

Statements found stale or contradictory while writing this page, and which side was true. Fixed in place unless
noted.

| Where | Stale statement | What is true (evidence) |
|---|---|---|
| README, top | "The mobile native path is written but has **not** run on a device yet" | iOS simulator, Android emulators and one physical Android phone ran the crash matrix (IOS-SIM, AND-EMU, AND-PHYS) |
| README, support statement | RN/Hermes: "none device-tested yet" | as above; versions in the matrix here |
| `packages/sdk-react-native/README.md` | "never run on a device, in Metro or on a real Hermes runtime" | Release builds on simulator / emulators / one phone, real Metro (METRO), real Hermes |
| `packages/expo-observability/README.md` | "not yet verified on a device"; "Nothing here has run on an iOS or Android device, simulator or emulator" | same; the section is kept as the record of the pre-device checks, with a note |
| `examples/rn-expo/README.md` | "Neither platform has run on a physical device yet" | Android ran on a General Mobile G510 in `b8cad8e`, the commit that added the OTA line to that README |
| STATUS, stage P2 | workers integration "in a draft PR, Sentry by default" | #923 merged and running on SNK dev (backlog A4); mobile merged (#932, SNK) |
| STATUS, stage P4 | "mobile Rust core, fix runner: out of scope (needs ADR)" | both implemented: ADR 0009 (opt-in), ADR 0010 |
| STATUS, stage table | `p0a.rs` "8 tests", `product.rs` "11", `insight.rs` "8" | 9, 13 and 10 test functions (`#[tokio::test]` count); counts removed from the table, totals per CI run here |
| STATUS, RFC §23 | "Android Java/Kotlin crash: on the emulator (API 34)"; "P0-B device crash … physical device and Android none"; "ACK loss not tried on a device" | Android: API 34 + API 29 emulators and a physical API 31 phone; ACK loss: Android emulator (ACK-DEV) |
| STATUS, last section | "Docker image and Compose profile written but not built or run" | CI-image builds both architectures and starts the profile on every push; STAGING runs it |
| STATUS "Backup restore: not run" vs `p2.5` B3 ✅ "drill restores on an empty machine" | **neither is proven**: `deploy/aws/backup.sh` (`bb0c1b3`) runs a drill at setup, so it was probably run on staging, but no result is recorded; G4 asks for it. Both now say so |
| STATUS "Dal doğrulaması" | `cargo test --workspace` "424 passed, 3 ignored" | true at `f94e27d` (kept, it is a dated record); at `ec6f42c` CI-rust ran 494 passed, 5 ignored |
| Backlog A1, F7, F11 ("0.5.0 is the release") vs wire-v1 §"Client requests", §"Job attempts", ADR 0011 addendum ("SDKs up to 0.5.0 sent …") | **the version 0.5.0 means two things**: the protocol texts call the code before `c2b0de6` / `88dc292` "0.5.0", but those changes landed after the bump and nothing was published as 0.5.0. The texts now say "published SDKs (0.3.0 / core 0.4.0) and `main` before the change" |
| Backlog A2, A4 | SNK web "moves to 0.4.0", "#924 waits for A2 (0.4.0)" | A1 says 0.4.0 `react-native` must not be published and all six go out as 0.5.0; SNK web waits for 0.5.0 (SNK) |
| Backlog A6, first line | "draft PR #927 … never tried on a device; iOS never built" | superseded by its own sub-item: #932 merged, iOS simulator and Android builds ran; delivery proven from iOS only (SNK) |
| `p4-saglamlastirma-kapsam.md` §G18 | (no "Bitti sayılması" line, unlike G1–G17) | not fixed: the criterion is the owner's to write; the backlog says so and uses the section's items meanwhile |
| `p2.5` C2 / C3 limits | "Recovery … sends no recovered message"; "a rule cannot be edited" | `notify_recovery` and `PATCH …/alert-rules/{id}` exist (backlog A11, README "Alerts") |
| VERIFICATION "Packages", backlog A1 | "17 commits changed SDK sources after" `e77f28b`; command `git log e77f28b..HEAD -- packages/*/src` | 25 commits (2026-11-14); the command, with the pathspec quoted as git needs it, matches nothing: `':(glob)packages/*/src/**'` |
| `packages/sdk-react-native/README.md` | "Versions 0.3.0 and 0.4.0 failed" the Metro check | `@getargus/react-native` was never published as 0.4.0 (npm: 0.0.0-stage, 0.3.0); the 0.4.0 build was local |
| `docs/releases` ranges | everything after `0aebf7d` is new in core 0.4.0 → 0.5.0 | published core 0.4.0 already contains `e4c1c3f` (`attributes.critical`) and `713c8c8`; `c4dd182` (quota answers) is already in 0.3.0. The CHANGELOG says so |
| `@getargus/react-native` manifest | `react` an optional peer | the package entry imports `react`: installing without it fails (`Cannot find package 'react'`); now a required peer |
| `docs/STATUS.md` language | the owner's brief says STATUS is in English | it is in Turkish; kept Turkish. This page is English |
| (2026-11-14) VERIFICATION "Packages", README, backlog A1 / A2 / A4 / A6 / G3, `docs/releases/*`, wire-v1, ADR 0011 addendum | "0.5.0 is the release" / "waits for the 0.5.0 npm release"; "SDKs up to 0.5.0 sent …" | 0.5.0 was cut on 2026-11-13 and never published; SDK changes after the cut made it a skipped number. 0.6.0 (cut 2026-11-14) is the first release after core 0.4.0 / the others 0.3.0. History texts say "published SDKs before 0.6.0 (… up to 0.3.0)"; the wire fixtures recorded at the 0.5.0 cut keep their version |

Not established from the repository: the exact Chrome, Expo SDK patch, Xcode and Android Studio versions of the
recorded runs; the Android version of the SNK test phone; whether the restore drill ever succeeded; whether the CI
fix-runner sandbox test ran `bwrap`; anything about SNK beyond the commits and PR numbers above.
