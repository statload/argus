# ADR 0023 — Mobile crash capture as a matrix; consent for native reports; how abnormal exits are classified; native delivery when JavaScript never starts (design)

Status: accepted (sections 1–4), proposed (section 5, design only) · 2026-11-14 · Builds on ADR 0009 (mobile Rust core), 0015 (flight recorder), 0020 (mobile symbols from the build)
Code: `scripts/crash-matrix/matrix.json`, `scripts/crash-matrix/run.py`, `scripts/{ios,android}-crash-matrix.sh`;
`packages/sdk-core/src/client.ts` (`consent`), `packages/sdk-react-native/src/{index,native}.ts`;
`packages/expo-observability/ios/Core/{ArgusCapture,RunStore}.swift`, `ios/KSCrashCollector.swift`,
`android/…/ArgusCapture.kt`, `android/…/core/RunStore.kt` (`ConsentPolicy`); `crates/worker/src/process.rs`
(`requeue_native_wrappers_of_js_fatal`), `crates/symbolication/src/report.rs` (`exit_kind`, `evidence`, `stack_unavailable`)
Proof: the matrix runs in `docs/evidence/g6-crash-matrix-2026-11-14/` (VERIFICATION key G6-MATRIX), `crates/e2e/tests/p0a.rs`,
`packages/sdk-react-native/test/consent.test.ts`, `crates/symbolication` report tests

## 1. One matrix, as data

Seven hand-written cases per platform (two shell scripts, two checkers) covered the happy paths. G6 asks for many more
cells — every capture path × storage × Rust core on / off × `beforeSend` × consent × network — and for an honest
"not supported" where the platform gives nothing. Keeping that as code would make the expectation invisible.

Decision: `scripts/crash-matrix/matrix.json` is the single definition. A **configuration** is one install of
`examples/rn-expo` (build: core off / on; storage; `beforeSend` present / absent / dropping crash events; consent); a
**scenario** is a list of steps (launches with `ARGUS_SCENARIO`, network modes of the driver's own proxy — online,
offline, ACK dropped after commit, response held while the app is killed, every second upload reset — and host
actions: SIGKILL, reinstall over the running app, answering an ANR dialog); every **cell** states what must be on
the server: captured or not (with the reason), classification, identity fields, exactly one occurrence, the
symbolicated file and line (located in the example's sources, so edits follow). `support` entries turn a cell into
`not_supported: <reason>` per platform / build / API level / device class; such a cell is still run where it can be,
and fails if anything pretends otherwise (a crash issue appears).

One Release build serves several configurations: the example reads a launch configuration (`ARGUS_CONFIG`, launch
environment on iOS, intent extra on Android) before `init`. Only core on / off needs a second build. The driver
reinstalls the app per configuration (fresh data), attributes server events to scenarios by time window (scenarios
run one after another and end with a delivering launch; something delivered late shows up in the wrong window and
fails there), reads them from Postgres (observations are not listed by the API) and from the API (frames,
operations), and writes a JSON result plus a table. The two entry scripts stay; the two checkers are gone.

## 2. Consent for native-origin records

There was no consent concept at all. A native crash report is captured before JavaScript exists, and with the Rust
core and no `beforeSend` hook it is queued before JavaScript too — so "the app decides in JavaScript" is not enough.

Decision:

* `init({ consent: 'granted' | 'withheld' })` (default `granted`, i.e. unchanged behaviour for apps without a consent
  flow) and `setConsent(state)` in `@getargus/core` / `@getargus/react-native`. Withheld: every event is dropped
  before the queue (health counter `consent`), the queue is cleared, nothing captured while withheld is sent later.
* The SDK's own `sdk.health` self-report (ADR 0022) is telemetry too: it is not emitted while consent is withheld
  (skipped, not dropped, so it does not keep counting itself). `getDiagnostics()` names the state
  (`consent_withheld`, severity info) so "why does Argus show nothing?" has its answer on the device.
* Native code persists the decision (`<argus root>/consent`) and records it per run (`runs/<id>/consent`: inherited at
  native start, updated by `setConsent`). The JS SDK hands its `init` consent to native code **before** the first
  drain.
* A native report is deleted on the device, unsent, when consent is withheld **now** or was withheld **when its run
  ended** (`ConsentPolicy.mustDelete`, Swift and Kotlin). Both the drain and the Rust core's before-JavaScript path run
  the same purge first, so the core path cannot queue what the drain would refuse. A run without a recorded consent
  (an app that never used consent, a module older than this) is treated as before: sent.
* Capture itself stays on while consent is withheld (a crash is written to the app's own private storage and deleted
  at the next start): turning capture off would lose crashes of a run in which the user grants consent later, and the
  report never leaves the device either way.

What consent means on the Rust-core path: the decision on disk at native start, i.e. the user's last decision. A
change takes effect for the queue the moment `setConsent` runs (purge) and for reports from the next launch on.

The same section fixes a second inconsistency on that path: the core scrubs a report it queues before JavaScript
with its **default** rules. An app with its own `scrub` options (extra sensitive keys, attribute allowlists) now keeps
its crash reports on the JavaScript path (`crashReportsBeforeJs: false`), where those options apply — exactly as an
app with a `beforeSend` hook does.

## 3. One failure, one issue — independent of arrival order

The worker demoted a native wrapper of a fatal JS error (`RCTFatalException…`, `JavascriptException`) to an
observation only when the JS error of that run was already stored. Arriving the other way round (a later batch, a
retried upload) the wrapper stayed an issue until somebody reprocessed the project. Now processing a fatal JS error
queues the still-counting wrappers of its run for reprocessing (idempotent, one job per event), and the existing rule
demotes them.

## 4. Abnormal exits: what each platform tells the app, what Argus records

Every crash-like event's derived state now says how the process ended (`exit_kind`), what that rests on
(`evidence`) and, when there is no stack, why (`stack_unavailable`). Only `in_process_handler`, `os_tombstone` and an
OS exit record that says CRASH / CRASH_NATIVE without a captured twin are crashes; nothing is inferred from a normal
termination. `heuristic` is reserved: no rule produces it today.

| Exit | iOS: what the next launch can know | Android: what the next launch can know | Argus records | Stack |
|---|---|---|---|---|
| Native crash (signal, Mach exception, NSException, C++) | KSCrash report written in process | uncaught handler record (Java/Kotlin); OS tombstone (API 31+) | `crash`, evidence `in_process_handler` / `os_tombstone` | yes |
| Fatal JS error | JS error persisted before death + `RCTFatalException` report | JS error + `JavascriptException` record + exit record | one issue (JS); wrapper `observation`, `js_fatal_error_reported_separately` | JS stack |
| Java heap OOM (`OutOfMemoryError`) | — | uncaught handler record | `crash` | yes |
| Jetsam / low-memory kill | nothing in process (SIGKILL); MetricKit daily aggregates only | exit record `LOW_MEMORY` (API 30+) | nothing (iOS); `observation`, `low_memory_kill` (Android) | none exists |
| ANR | — | exit record `ANR` + OS thread dump text (API 30+) | `anr` (an issue, not a crash) | OS dump as text, not resolved |
| Watchdog (0x8badf00d) | nothing in process; MetricKit `MXCrashDiagnostic` (device, not simulator) | (ANR above) | nothing (iOS) | — |
| Force-stop / swipe-away / `am force-stop` | nothing | exit record `USER_REQUESTED` / `USER_STOPPED` | not reported (Android: counted `exit_ignored:*` in health) | — |
| SIGKILL from outside | nothing | exit record `SIGNALED` | `observation`, `signal_kill` | none exists |
| Normal exit (`exit(0)`) | nothing | `EXIT_SELF` | not reported | — |
| Upgrade kill | nothing | `PACKAGE_UPDATED` | not reported | — |
| Uncaught record unreadable (corrupt) | the report is deleted, counted (`unreadable_report_deleted`) | the OS exit record `CRASH` becomes the crash | `crash`, evidence `os_exit_record`, `stack_unavailable` set (Android); nothing (iOS) | no |

Below API 30 Android has no exit records and below 31 no tombstones: those cells are `not_supported` in the matrix,
and health says so (`android_exit_info: false`, `android_tombstone: false`).

Rejected for now: an iOS "foreground abnormal exit" heuristic (previous run ended in the foreground without a report,
no upgrade, no reboot → "probably OOM or watchdog"). It cannot tell OOM from watchdog from a debugger kill, it would
be the first guessed record in Argus, and it cannot be verified on a simulator (no jetsam, no watchdog). The sound next
step is MetricKit: `MXCrashDiagnostic` carries watchdog terminations with a termination reason and a call-stack tree
(delivered on the next launch from iOS 15), and `MXAppExitMetric` gives per-day counts of memory-limit, watchdog,
background-task and normal exits. Both need a physical device to verify; they would be recorded with evidence
`os_diagnostic` / as aggregates, never as per-run guesses.

## 5. Native delivery when JavaScript never starts (design, not built)

A crash loop before the JS bundle loads (a native module that throws in `didFinishLaunching` on every start, a corrupt
OTA bundle that dies before `init`) leaves every report on the device: delivery is started by JavaScript. The core
already has the delivery state machine (ADR 0009, `ARGUS_OP_FLUSH_NEXT` / `_RESULT`); what is missing is a decision on
five points.

* **Ingest key.** The DSN is public by design (it is in every JS bundle). The config plugin would write it into
  Info.plist / the manifest (`ArgusIngestDsn`) only when the app opts in (`nativeDelivery: true`); without it native
  code never sends. It is the same key the bundle carries, so nothing new is exposed.
* **Privacy without JavaScript.** Native code sends only what it may decide alone: consent as persisted (section 2;
  no recorded consent = the app's default, which an app with a consent flow must set to `withheld` at build time),
  the core's default scrubber, and only when the last JS claim said "no `beforeSend`, no custom scrub options, no
  recorder store" (the same condition as `crashReportsBeforeJs`). An app with a `beforeSend` hook never gets native
  delivery: its hook would be bypassed.
* **Ownership and dedup.** One queue, one owner per moment: native delivery runs only while JavaScript has not claimed
  the queue in this process, and only after a start that did not reach `init` within N seconds (a marker the JS
  claim clears). The server dedups by event id, so a report sent by native code and again by JavaScript after an ACK
  loss is one occurrence (proven by the `ack_loss` / `kill_during_send` cells); the core removes a record only on the
  server's per-event ACK, as JavaScript does.
* **Crash loops.** A start counter in the run store: after 3 starts that died before JavaScript within 10 minutes,
  native code sends at most one batch per start, crash reports first, newest report of an identical fingerprint
  only, and stops after 5 such starts per day (the server's quota answers stay authoritative).
* **What it does not do.** No telemetry, no sessions, no recorder: crash reports only. No retries in the background
  (no background task): the next start retries.

Size: the config plugin key, a small Swift / Kotlin driver around the existing core operations, the start counter,
and matrix cells (`crash_loop_before_js`). Not built in G6: it changes delivery ownership, which deserves its own run
on devices; nothing in G6's "done when" depends on it.

## Consequences

* A matrix cell is the unit of evidence for mobile capture; VERIFICATION cites cells, not scripts.
* `setConsent` is a new API in three packages (change records, upgrade note: apps with a consent flow should pass the
  stored decision to `init`).
* Consent is enforced on the device; the server cannot know about consent and does not try.
