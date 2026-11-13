# ADR 0015 — SDK flight recorder and feature flag correlation

Status: accepted · 2026-11-13 · Scope: P3 F7 (flight recorder) and F10 (flag / experiment correlation); consumed by F8
(coverage) and F9 (reproduction recipe)
Builds on ADR 0004 (tenant isolation), ADR 0007 (minimum volume, the one-sided test, "insufficient data" as an
answer), ADR 0008 (triage tools), ADR 0009 (TypeScript SDK and Rust mobile core stay identical; conformance corpus)
Code: `packages/sdk-core/src/{recorder,recorder-persist,flags}.ts`, `client.ts`;
`packages/sdk-browser/src/recorder-tail.ts`; `packages/sdk-react-native/src/{recorder-store,native}.ts`;
`crates/mobile-core/src/{scrub,crash,limits}.rs`; `crates/domain/src/{validate,wire,flags}.rs`;
`crates/storage-postgres/src/flags.rs`, migration `0016`; `crates/server/src/flags/`
Contract: `docs/protocol/wire-v1.md` §3.1 `recorder`, §3.2 `flags`, §9.1 · Proof: `packages/sdk-core/test/{recorder,flags}.test.ts`,
`packages/sdk-browser/test/recorder.test.ts`, `packages/sdk-react-native/test/recorder.test.ts`,
`crates/e2e/tests/{recorder,flags}.rs`, `fixtures/conformance`, the real runs in `scripts/p1-real-e2e.sh` and
`scripts/mobile-recorder-crash.sh`

Two features, one ADR: both answer "what was the state of this user when it broke", both add one bounded field to
the error event, and on mobile they share the same store.

# Part 1 — Flight recorder (F7)

## What existed

One ring of 100 events: `breadcrumb()` and telemetry that session sampling held back, flushed in order when an error
was captured. Three things were wrong with it as a recorder:

* one budget for everything — 100 polling requests evicted the navigation and the state that explained them;
* nobody could tell an empty ring from an overflowed one;
* it lived in JavaScript memory, so a native crash — the case it matters most for — took it along.

## Record classes with their own budgets

| Class | Holds | Browser / mobile | Server (`ringScope: 'trace'`) |
|---|---|---|---|
| `navigation` | navigation, vitals, lifecycle held back by sampling | 30 / 16 KiB | 30 / 16 KiB |
| `network` | request summaries held back by sampling, failures included | 40 / 32 KiB | 200 / 128 KiB |
| `operation` | domain events and spans held back by sampling | 40 / 32 KiB | 200 / 128 KiB |
| `dependency` | events a collector holds on purpose (`delivery: 'ring'`, ADR 0016): successful database / cache / HTTP calls | 40 / 32 KiB | 400 / 256 KiB |
| `breadcrumb` | `breadcrumb()` | 100 / 64 KiB | 200 / 128 KiB |
| `state` | `mark()`: connectivity, memory warning, app / auth state | 20 / 8 KiB | 20 / 8 KiB |
| `console` | `console.error` / `warn`, **opt-in** | 20 / 16 KiB | 50 / 32 KiB |

Entries **and** bytes; eviction is per class, oldest first; an error flushes everything in creation order (servers:
the error's own trace and the traceless entries — `ringScope: 'trace'` works as before). At most 290 entries /
200 KiB in a browser or app. The breadcrumb class keeps the 100 the ring had. Server budgets are larger because one
recorder is shared by every request in the process. `ringSize` still works: it is the total cap, with every class
allowed to fill it; `0` switches the recorder off.

Console capture is off by default: console output is free text nobody wrote for a third party. When on, an argument
that is an object is recorded as `[object]`, never serialized.

## Deferred scrubbing — decided for privacy first, then measured

Recording used to build and scrub every entry. Scrubbing is seven pattern passes per string; that is the cost of a
breadcrumb, paid for entries that are almost never sent.

**Decision: an entry is scrubbed when it leaves memory, and it can leave memory in exactly three ways** — flushed to
the spool with an error, written to a recorder store, or read through `getRecorderEntries()`. All three go through
one function (`materialize` in `client.ts`): `beforeSend`, then the scrubber of wire-v1 §10. Nothing unscrubbed is
ever serialized, written or sent.

Why that is not a privacy regression: until then the entry is a copy of data the application already holds in the
same process memory. The risk a scrubber addresses is data leaving the process; that boundary is unchanged, and it
is enforced by construction (the entry's event is only reachable through `materialize`) rather than by convention.

What it must not cost: correctness. So recording takes a **bounded structural copy** of the attributes — strings
are shared (immutable), containers copied, getters read once, depth / key / array limits and cycle markers applied
as the scrubber would — and estimates the size in the same walk. Later mutation by the application cannot change
what was recorded, and `scrub(copy) == scrub(original)` (tested with hostile input). An entry estimated above 16 KiB
is scrubbed immediately, which bounds its strings; one that still exceeds its class's bytes is not held and is
counted as evicted. Ids, sequence, clocks, session and ambient (per-request) context are stamped when the entry is
recorded; only the formatting of the timestamp is deferred.

Two smaller findings from measuring: the per-id call into `crypto.getRandomValues` cost more than everything else in
a breadcrumb (ids now draw from a 1 KiB pool), and a disabled recorder now returns before building anything.

Measured, best of five rounds of 50 000 calls, a breadcrumb with seven attributes one of them nested
(`scripts/recorder-bench.mjs`; Chrome numbers from two real runs, `scripts/p1-drive-browser.mjs`, on a machine that was busy with other builds):

| | Node 24 (arm64) | Chrome (headless, real app) |
|---|---:|---:|
| record a breadcrumb | 1.1–1.2 µs | 2.4–2.7 µs |
| record a breadcrumb without attributes | 0.7–0.9 µs | — |
| record a state mark | 0.6–0.7 µs | — |
| scrub one entry (now at flush / persist) | 5.0 µs | 9.5–10.7 µs |
| the same breadcrumb scrubbed when recorded (before) | 8.1–8.5 µs | ≈ 12–13 µs (sum of the two rows) |
| recorder switched off | 0.01 µs | — |

## Honest metadata

The error (or crash) event carries `recorder` (wire-v1 §3.1): per class how many entries were flushed, their bytes
and how many older ones had been evicted, plus `window_ms`. F8 can say "the 40 newest network entries were kept;
340 older ones were evicted". A new top-level field rather than a key under `attributes`: attributes belong to the
application (it may use the name, `beforeSend` edits them, `fitEvent` drops them when an event is too large) and the
server would have to trust free-form JSON. The server rebuilds the field from the named numbers and drops the rest.
Each flushed entry is tagged `attributes.argus_recorder = <class>` so a timeline can tell held context from events
that were sent on their own.

In `trace` scope the evictions are counted per trace (bounded: 2048 traces); beyond that the count is a lower bound
and the field says so (`evicted_exact: false`).

## Surviving a native crash (React Native + Expo)

**Decision: the recorder is mirrored to a store keyed by the native `process_run_id`, through the storage the app
already gave the SDK for its queue — a SQLite table or MMKV entries. No new native code.**

* *Written*: scrubbed entries in batches — at most once per second or per 32 entries, at once when the app goes to
  the background and after an error flushed the recorder. A mirror, not a log: evicted and flushed entries are
  removed, so the store is bounded by the recorder's own budgets. The flag set (part 2) is written at every change.
* *Read*: the next launch drains native crash reports as before. For a report whose run has a stored recorder, the
  entries are spooled ahead of the crash event and the event gets `flags` and `recorder` (`recovered: true`). The
  store of a run is deleted when the server confirmed its crash report; a run without a report is deleted at once.
* *Lost*: entries recorded within the last batch interval before the process died. That is the price of no I/O per
  breadcrumb, and it is stated (wire-v1 §9.1).

Alternatives considered:

* **The native context sidecar** (`persistContext`): a fixed 1 KiB two-slot record with five string fields, written
  on the hot path with its own crash-safe format. Flags (up to 8 KiB) and a recorder do not fit, and widening it is a
  new on-disk format in Swift and Kotlin for data that needs no async-signal safety — it is read on the next launch.
* **The Rust core's queue** as the store: its records are the delivery queue; anything put there is sent. Parking
  recorder entries in it would need a "held" record state in the queue format, the TypeScript spool and the
  conformance corpus, and a rebuilt native binary — for a core that is opt-in.
* **A new native ring file**: the right home if recording ever has to survive without the JS storage adapters, and
  the `RecorderStore` interface is the seam for it. Not needed to get the behaviour.

Consequences that had to be decided with it:

* An app built with the Rust core lets native code queue crash reports *before JavaScript starts* (ADR 0009). The
  pre-crash context is joined in JavaScript, so with a recorder store the SDK claims the queue with
  `crashReportsBeforeJs: false` and the reports come through the drain — exactly what already happens for an app
  with a `beforeSend` hook. Delivery needed JavaScript in both cases.
* `ingestPrepared(crash)` no longer flushes the *current* run's recorder with a report of a previous run: that was
  context of the wrong run.
* A breadcrumb recorded before the first event created the session gets the session of the error that flushes it;
  otherwise it would be missing from that error's timeline.

Run for real (`scripts/mobile-recorder-crash.sh`): the example app records a state mark, 132 breadcrumbs and two
flags, waits 2.5 s and dies natively — `EXC_BAD_ACCESS` on the iOS 26.4 simulator, an uncaught Java exception on an
API 34 emulator. On both, the next launch delivered the crash with 101 recorder entries in its timeline (scrubbed),
`recorder: { recovered: true, breadcrumb: { count: 100, evicted: 32 }, state: { count: 1 } }` and the two flags;
the clean run before it left nothing on the server. SQLite store on both; MMKV only against a fake.

Without the native module, with `persist: false`, or without SQLite / MMKV there is no store; health says which
(`recorder_persist`, `recorder_store`). A failing store switches persistence off for the run; recording continues.

## Browser: one bounded write on `pagehide`, nothing on error

An error in a browser is captured by JavaScript, and capturing it flushes the recorder into the IndexedDB spool at
that moment: persisting anything "on error" would write the same data twice. What a page does lose is the recorder
of the *previous document* — a reload or a hard navigation starts empty.

**Decision: on `pagehide` the newest 50 entries / 32 KiB are written once to `sessionStorage`, scrubbed, and taken
back by the next document of the same tab and the same product session.** `sessionStorage` because the write must
be synchronous (an IndexedDB transaction may never finish in `pagehide`), per tab, and gone with the tab. Measured in
the real Chrome run: 0.5–0.6 ms for a full tail (50 entries, 29.5 KB) including scrubbing them; `performance.now()` is
quantized to 0.1 ms there. No periodic write, no write while the page lives. A page restored from the back/forward
cache still has its recorder, so the stored copy is dropped. `recorderTail: false` switches it off.

## API

`breadcrumb()` unchanged. New: `mark(name, attrs)`; `init({ recorder: { classes, maxEntries, console,
persistIntervalMs, enabled } })`; `getRecorder()` (fill, budgets, evictions) and `client.getRecorderEntries()` for
debugging. The Sentry-style compat entry points (`addBreadcrumb`) are untouched.

# Part 2 — Feature flag / experiment correlation (F10)

## Capture

`setFlags({ key: variant })` (replaces the set), `setFlag(key, variant | null)`, `clearFlags()`, `getFlags()`.
`watchFlags({ getAll, onChange? })` follows any provider without depending on it. No example app or document in the
repository uses a flag product, so exactly one concrete adapter ships: `openFeatureHook(setFlag)`, an OpenFeature
`after` hook (the vendor-neutral API; variant name preferred over value). Servers evaluate flags per request, where a
process-wide set would be wrong: `captureException(err, { flags })` and the ambient context's `flags` are merged over
the client's set.

Bounded (wire-v1 §3.2): 64 flags per event, keys of 64 characters, variants a string of 64 characters, a boolean or
a number. On `error` / `crash` events — the set in effect at that moment — and on the session events that declare
exposure. Not on telemetry.

**Flag keys are not checked against the sensitive-key list.** `new_token_flow`, `password_reset_v2`, `card_form` are
flag names; redacting their variants would remove exactly the data the feature exists for. String variants do go
through the value rules (JWT, bearer, e-mail, URL, card, phone, identity number): a secret passed as a variant by
mistake is not stored. The same in the TypeScript scrubber, the Rust mobile core and the server.

For a native crash the set is in the recorder store's head for the run, written at every change (part 1).

## Why exposure is a requirement, not a nicety

"All 12 affected sessions had `checkout_v2=on`" means nothing if every session has it. The claim needs the sessions
that did **not** fail. So the SDK declares the set per session: on `session.start`, and with one `session.flags`
event when the set changes afterwards (changes within a second are one event; at most 20 per session; an empty set
is not reported — "no flags" and "an SDK that reports none" look the same). `flagExposure: false` switches it off.

Only **declared** sessions are compared, on both sides. A session that reports flags only on its error events (an
older SDK, flags per capture, a backend) is by construction an affected session; counting it would put the numerator
into the denominator. When the affected sessions did not declare, the answer is `exposure_unknown` and says how to
enable exposure. Server-side SDKs have no sessions: their flags are listed with the error counts and never compared.

## Storage (migration 0016)

* `occurrence_flags` — the evaluations of one error occurrence, keyed by event and joined to `issue_occurrences`.
  A rollup keyed by issue would have to follow regrouping, merging and un-assignment, and a distinct-session count
  cannot be decremented; a narrow per-occurrence row aggregated on read (indexed by issue, newest 50 000) needs none
  of that and never reads a payload.
* `session_flags` — every (flag, variant) a session reported and whether it declared. One row per session; it is the
  dedup that makes the rollup exact under retries and reprocessing (asserted by replaying every event).
* `flag_exposure` — the denominator rollup: sessions per environment + release + day + flag + variant, all and
  declared. The high-volume side, and the one that must not be computed from events.

Bounded per session (256 pairs, 8 variants per flag), so a "flag" that streams values cannot fill the rollup. All
three tables are tenant-scoped under row level security; `occurrence_flags` and `session_flags` go with their
occurrence / session (retention, subject deletion), `flag_exposure` with the session aggregate (90 days).

## Correlation

For each variant `v` of a flag, among declared sessions in the issue's environment + release scopes and window:
`a` affected sessions with `v` of `A` affected with any variant, `n` exposed to `v` of `N` exposed. If the variant
made no difference each affected session would have `v` with probability `n / N`; the p-value is the binomial tail
`P(X ≥ a)` — the test of ADR 0007.

* **Minimum volume**: `A ≥ 5`, `n ≥ 30`, `N − n ≥ 30`. Below that: `insufficient_data`, with the reason per flag.
* **Multiple comparisons**: every comparison of one answer is one family, Holm–Bonferroni at family-wise 0.01 (the
  level ADR 0007 uses for purely statistical claims). Holm rather than Benjamini–Hochberg: an answer that names a
  flag is acted on, so the error to control is "any false finding in this answer", not a rate over findings.
* **Effect**: `only` when no affected session had another variant; `mostly` when the rate with the variant is at
  least 2× the rate without. A significant 1.5× difference is listed and not named.
* More than 20 variants: a value, not a flag; skipped (`high_cardinality`). One variant only: `single_variant`.

The wording is "occurs only / mostly with `flag=variant`" plus the four session counts, both rates and the ratio.
Never "caused by": every answer carries `cannot_conclude` — a variant is rolled out to a population, and the
population may be what differs.

False-positive control, with fixed seeds: `crates/domain/src/flags.rs` simulates 400 issues × 30 unrelated flags (at
most 4 may name a flag; a planted effect is found in ≥ 45 of 50 runs), and `crates/e2e/tests/flags.rs` sends 300
sessions with 25 unrelated flags through real ingest — one variant there reaches p ≈ 0.003 with 3× the rate, which
alone would have been reported as "mostly", and is not.

## Surfaces

`GET /api/v1/projects/{project}/issues/{issue}/flags[?from&to&release]`; `flags` (and `recorder`) on the event
detail, on timeline rows and on bundle samples (for F9); `flags` summary in the investigation bundle and
`evidence.flags` in the handoff document (additive within `argus.handoff` v1); MCP `get_issue_flags`; the triage
agent's tenth read tool of the same name (`PROMPT_VERSION` 6; flags add no evidence-reference kind of their own — a
finding is cited through `issue:`, so the triage reference → coverage-dimension map of ADR 0014 is unchanged).

Under the bundle's byte budget these sections are trimmed like the others, least valuable first: the timeline rows'
copies of `flags` / `recorder` go in the second step (the sample keeps its own, `get_session_timeline` has every
row's), the flag findings with the other per-section detail, the sample's copies with its attributes; `flags.status`
stays to the end. Past the last ordinary step the bundle falls back to a floor of totals, statuses and identifiers
with clipped strings, whose size does not depend on the data, so `max_bytes` holds whatever sections exist
(`crates/e2e/tests/flags.rs`, `a_bundle_full_of_flags_and_recorder_accounts_still_fits_its_byte_budget`; the floor's
worst case is a unit test in `crates/server/src/query.rs`). Before this, nothing trimmed the rows' copies and the
ladder simply ended: such a bundle came out at 75 KB for a 4 KB or a 48 KB budget.

## What the other features read from these two fields

* **Dependency context (ADR 0016).** Successful dependency calls are held "in the ring" by `EventInput.delivery:
  'ring'`. The ring is now the recorder, and those events are the highest-volume ones a server produces, so they get
  a class of their own, `dependency`, with the largest server budget (400 / 256 KiB): they can evict neither
  breadcrumbs nor operations. `delivery: 'always'` bypasses SDK sampling as before. A held call is no longer built
  and scrubbed when it is recorded — only if an error sends it.
* **Coverage (ADR 0014).** `timeline_window` and `telemetry_loss` read the `recorder` account of the failing event
  instead of assuming the documented ring size: "what precedes the failure is what the recorder held — 142 entries
  (network: 40 kept, 340 evicted; …)", `recorder_evicted` (the context starts later than the session, with
  `window_ms`), `recorder_recovered` (read back after a crash: the last batch interval may be missing),
  `recorder_evicted_telemetry` (held telemetry the error could no longer send) and `recorder_entries_not_stored` (the
  SDK says it sent N entries of a class and fewer are stored — server-side sampling or quota, counted only when the
  whole session up to the failure was examined). An event without the field (older SDK) is judged as before, with
  the default stated as an assumption.
* **Reproduction recipe (ADR 0014, repro-v1).** `environment.feature_flags` is `captured` with the failing event's
  `flags`; the browser's state marks are named `network.offline` / `network.online`, the names the recipe already
  reads for `environment.network_changes`.

# Verification of the combined branch (2026-11-13)

Run on the branch at the commit that completed both features (`f94e27d`; later commits are documentation only), on
the development machine:

| Check | Result |
|---|---|
| `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -D warnings`, third-party record | pass |
| `cargo test --workspace --locked` against Postgres 18 (`:54445`) | pass — 424 passed, 3 ignored (the same three measurement / paid-API tests as on `main`) |
| `pnpm -r build`, `pnpm -r typecheck`, `pnpm -r test` | pass — sdk-core 129, sdk-browser 74, sdk-react-native 159, sdk-node 124 (+6 skipped: real Postgres / Redis driver tests without `PG_URL` / redis-server, as on `main`), build-tools 86, dashboard 113, expo 7 |
| `scripts/mobile-core-build.sh` + `native-core.js report --budget` + `check` | pass; every `.so` under its budget |
| `scripts/rn-metro-bundle-check.sh` (packed SDK under a real Metro, iOS + Android) | pass |
| Real Chrome, `scripts/p1-real-e2e.sh` (headless Chrome 9334, Argus `:8794`) | pass; recorder flushed 101 entries with the account above, the previous document's tail arrived after a reload; this run measured 1.6 µs per breadcrumb, 6.2 µs per scrubbed entry, 0.3 ms for the `pagehide` tail (50 entries, 29.6 KB) |

**iOS crash matrix, before / after.** The first matrix run on the branch failed twice (a fourth native crash from
the recorder scenario in the same project; `crash_context.uncertain: true` on the pre-JS crash), on a machine at a
load average of ~200. It was re-run on a quieter machine (load ~10), each side with a fresh project and its own
Release build on the iOS 26.4 simulator: the baseline (`main` `bd77b6b`) and the branch (SDK and native code as at
`f94e27d`) both pass 7/7 with identical rows (same files and lines, adjusted for the example's moved lines), six
issues each, and `uncertain: false` on all three crash contexts, including the pre-JS one. The earlier failure was
therefore the shared project and the load, not the change; the race it exposed (the first context write is
asynchronous, a crash inside `didFinishLaunching` can win it) is real and stays reported as `uncertain` when it
happens.

**Android crash matrix.** One run on the branch's Release build (API 34 emulator, R8): 7/7, the Google `retrace`
comparison identical over 20 lines, the native `.so` crash and the OS tombstone resolved. No baseline run on
Android, and no second run: the APK carries its project's DSN and the checker requires exactly one occurrence per
build, so a repeat needs a new build.

Not verified: a physical device; the matrix with the Rust core switched on (`ARGUS_RUST_CORE=1`; the logs of these
runs do not show it set, so they are taken as the default build without it);
a real flag provider; load (neither the recorder's memory under a long session nor the three flag tables at
production volume); the dependency-call overhead after the `dependency` class (ADR 0016's numbers predate it).

# What this does not do

* **Recorder** — entries of the last batch interval before a native crash are lost. No store when the Rust core
  queue is used without SQLite or MMKV. The store is written from JavaScript: a crash *before* JavaScript started has
  no recorder (it has nothing to record either). `bytes` is an estimate for entries that were never serialized.
  Android memory pressure is not marked (React Native reports `memoryWarning` on iOS only). Not run on a physical
  device. Flushed entries are ordinary events of their kind: a project's server-side sampling and quotas (wire-v1
  §12) apply to them, so a project that samples `domain` at 10 % stores the breadcrumbs of 10 % of sessions — the
  `recorder` account on the error still says what the SDK sent, and the drop counters say what the server shed.
* **Flags** — a finding is a statement about sessions, in the scopes and days the issue occurred; rollouts that
  correlate with platform, region or account age will show up as findings, correctly worded and still not causes.
  Exposure is counted on the day a session first reported a pair; the comparison is not stratified by day, so a flag
  whose rollout percentage changed inside the window mixes traffic of different periods. Sessionless (backend)
  errors are never compared. Subject deletion removes the session and occurrence rows but not the anonymous counts
  already added to `flag_exposure`. No dashboard screen.
