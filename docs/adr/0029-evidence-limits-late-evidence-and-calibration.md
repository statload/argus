# ADR 0029 — The limit of an inference: one statement everywhere, late evidence, settings in force, calibration

Status: accepted · 2026-11-14 · Scope: P4 G12 (`docs/scope/p4-saglamlastirma-kapsam.md` §G12) · Builds on ADR 0011 (causal graph),
ADR 0014 (coverage), ADR 0015 (flight recorder), ADR 0022 (diagnosis)
Code: `crates/server/src/coverage/model.rs` (`Coverage::limits`, `limits_markdown`, `drop_class`, `EVIDENCE_GONE`),
`crates/server/src/coverage/load.rs`, `crates/storage-postgres/src/{causal,quota,coverage,diagnosis}.rs`, `crates/worker/src/process.rs`,
migration `0025`, `apps/dashboard/src/components/EvidenceLimit.tsx`, `packages/sdk-core/src/recorder.ts`,
`packages/sdk-react-native/src/{native,sqlite-spool,mmkv-spool,index}.ts`
Proof: `crates/e2e/tests/evidence_limits.rs` (5 tests), `crates/e2e/tests/coverage_calibration.rs` (18 cases, evidence
`docs/evidence/g12-coverage-calibration-2026-11-14/`), `crates/e2e/tests/diagnose.rs`
(`a_phone_that_held_its_events_has_no_clock_skew`), unit tests in `coverage/model.rs`, `packages/sdk-core/test/recorder.test.ts`,
`packages/sdk-react-native/test/{native,init,sqlite-spool,mmkv-spool}.test.ts`, `apps/dashboard/src/test/limits.test.tsx`

## The problem

An inference made with missing evidence has a limit: "the backend side of this request was not observed", "the SDK
dropped events", "we do not know whether anything was dropped". Before this change the limit was stated differently
on every surface: the coverage endpoint had a score and gaps, the handoff Markdown printed "Coverage: HIGH" whenever
nothing capped the score — also when telemetry loss was `unknown` — and the dashboard judged a session timeline
"complete" with its own rule from other fields. And several kinds of loss never reached the score at all:

* losses the SDK counted and never reported (unreadable queue entries, crash reports native code deleted),
* server sampling judged with **today's** rates, so a rate lowered and raised again rewrote history,
* evidence that retention or a subject deletion took from a session was silently absent,
* a span that arrived after the worker examined its trace's errors never changed the stored links.

## Decision

### 1. One limits block, carried unchanged (`argus.limits` v1)

`Coverage::limits()` derives one block from the coverage model:

| Field | Meaning |
|---|---|
| `level` | the coverage score (unchanged rule: lowest cap among the gaps) |
| `known_complete` | true only when no gap caps the level, **every dimension was assessed** (none `unknown`) and **no note says evidence is gone** |
| `statement` | one fixed sentence per case: low, medium, high-but-not-assessed (names the dimensions), high-but-evidence-gone, high |
| `lowered_by` | the capping gaps, most limiting first |
| `not_assessed` | dimensions whose status is `unknown`, with their summary |
| `evidence_gone` | notes that say evidence existed and is not stored: `session_partly_expired`, `telemetry_expired`, `recorder_evicted`, `recorder_recovered`, `subjects_deleted`, `sdk_before_send`, `bundle_truncated` |

Where it is: `data.limits` of the three coverage endpoints and therefore of MCP `get_coverage` (a GET on them);
`limits` of the compact model the bundle (`coverage.model`) and the handoff (`coverage.completeness`) embed; the
handoff Markdown prints it with `limits_markdown` (the only renderer); the dashboard's issue page shows it with
`EvidenceLimit`, verbatim, from `GET …/issues/{issue}/coverage`. Nothing re-judges it on the way.

The score rule is not changed: a silent runtime (no health report) still does not lower a score — ADR 0014's reason
stands — but it can no longer be presented as complete: `known_complete` is false and the statement names
`telemetry_loss` as not assessed.

**Proof of "the same everywhere":** `evidence_limits.rs::the_limit_of_an_inference_with_missing_evidence_reads_the_same_on_every_surface`
builds four cases with missing evidence (no source maps; a failed request nothing answered; a runtime that never
reported; an SDK that reported `spool_corrupt` and `consent`), and for each asserts that the API route (read key), the
MCP tool over `/mcp`, the dashboard's own request (session cookie), the bundle and the handoff JSON carry the identical
block, and that the handoff Markdown contains exactly `limits_markdown` of it. One case's block is checked in as
`fixtures/limits/medium-failed-request.json`; the dashboard's test renders that file, so a wording change on the
server fails both sides.

### 2. Every drop reason an SDK can emit has a class

`drop_class` lists every reason of the SDK sources and every reject reason of the server, in classes with a gap code
each: `sdk_sampled_out`, `sdk_spool_eviction` (overflow, expiry, storage error, `spool_corrupt`), `sdk_rejected_by_server`
(quota, sampling, a deleted subject), `sdk_invalid_dropped` (too large, bad request, invalid / too old, unreadable or
refused native report), `sdk_consent_withheld`, and two notes: `sdk_before_send`, `sdk_repeats_suppressed` (a repeat of
an error already reported, a copy refused as a duplicate). A reason this server does not know is `sdk_other_drops`,
**medium**: unknown loss is loss. The unit test `every_reason_an_sdk_emits_has_a_class` scans the sources (sdk-core,
sdk-node, sdk-browser, sdk-react-native, expo-observability, mobile-core) for every quoted `drop(…)` and the
`OVERFLOW_REASON` tables, so a new reason fails the build until it is classified.

SDK side (change record `core-react-native-silent-losses-and-key-steps`, pending): the React Native SDK reports what it
knew and never said — `spool_corrupt` for unreadable SQLite / MMKV queue entries (also those found while opening),
`native_report_dropped:<reason>` from the native capture counters (`core_report_dropped:*`, Android exit-info store
over quota / unreadable, quarantined uncaught records), `consent` for reports deleted natively. Only the increase of a
monotonic counter is added.

### 3. Settings in force, not today's

`ingest_settings_history` (migration 0025) keeps every version of a project's ingest settings with the moment it was
stored; the versions that existed at migration are marked `bootstrap` (in force since an unknown moment). Coverage
judges server sampling with every version in force while the evidence was received — from the newest version stored
before the first receive time minus the settings cache TTL (30 s: another process may apply a change that late) to
the last receive time — and lists those versions in the evidence (`sampling_in_force`, `settings_changed_since`).
A version stored after the evidence does not apply to it. The history is kept as long as the errors (30 days), with
the version in force at the cutoff.

### 4. Late evidence: bounded, idempotent re-examination

The worker examines an error occurrence once, some seconds after it is grouped (ADR 0011 §6). Now a `span` or `network`
event of the occurrence's trace that is processed after that examination queues the occurrence again: only
occurrences examined before the event was received (2 s of slack for two server clocks), at most one pending
re-examination each (`reexamine_queued`, cleared by the examination: a burst of late spans costs one job), at most 3
per occurrence and 20 per event. The examination rewrites its own rows (ADR 0011), so a repeat never counts a link
twice. `causal_occurrences.trace_id` makes the check one probe of a small index per span, not a scan of the trace.
Errors need no such step: whichever of two errors is examined later stores the link from both sides. The same class of
problem was already solved for a native crash wrapper whose JS error arrives later (`requeue_native_wrappers_of_js_fatal`).

### 5. Clocks

No rule reads two clocks (ADR 0011); a test now holds that with clocks days apart: a phone 3 days behind, an API 23 h
ahead, a host 30 h ahead (clamped) produce exactly the edges of synchronised clocks, with `clock_skew` reported.

The diagnosis check "client clocks" estimated a runtime's offset as the **median** of `occurred_at − received_at`.
That difference is the clock offset minus the time the event waited on the device, so a phone whose queue held most
events (offline, batched delivery) read as a clock hours behind. The estimate is now the runtime's least-delayed event
(the maximum of the difference): waiting can only make a clock look behind. A clock that still reads behind is
described as "behind, or every event of the window was held that long" — the two cannot be told apart without the
batch's `sent_at`, which the server does not store. Staging shows this check as `warn` for SNK; the data there was not
read for this change (workers do not touch staging), so whether it was queueing or a real clock is not verified.

### 6. Retention and deletion are said

* `session_partly_expired` (note, evidence gone): the session summary counted more events than the timeline still
  holds; with a subject deletion completed since the session started the sentence says it may be that deletion
  (a sign-in or sign-out inside the session: deletion removes the events that name the deleted subject). It is said
  first, also when nothing else is left before the failure.
* `telemetry_expired` (note, evidence gone): the evidence is older than the retention of health reports and drop
  counters; telemetry loss is `unknown`, never "no report".

### 7. The flight recorder keeps the steps that explain a failure

Within a class the oldest entry that is not a key step (a failure: `outcome` error / timeout, span status `error`,
level error / fatal, HTTP ≥ 500; never a console line) is evicted first; with one shared cap (`maxEntries`, legacy
`ringSize`) console, dependency and network entries give way before breadcrumbs, operations, navigation and state
marks. Counts per class are unchanged.

## Calibration (measured)

`coverage_calibration.rs` runs 18 cases built from recorded SDK batches (`fixtures/wire-compat`), each with what is
known to be missing and its source (a G6 crash-matrix cell, an SDK code path, a server setting). Each case gets its own
project. The same file was run against the server and SDK payloads of `e49be16` (`ARGUS_CALIBRATION_SIDE=before`, the
crates of that commit in the working tree) and against this change:

| 9 cases with known missing evidence | before (e49be16) | after |
|---|---|---|
| score `high` (false high) | 6 | 2 |
| presented as complete (`known_complete`, or `high` where no `limits` existed) | 6 | 1 |
| the dimension holding the missing evidence says `complete` | 6 | 1 |

| 9 cases with nothing missing | before | after |
|---|---|---|
| not `high` (false low) | 4 | 3 |

Fixed: corrupt queue entry lost, exit-info report over quota, core-refused report (SDK now reports), sampling lowered
then raised (settings in force), retention inside the session (said, not complete). Still false high:
`rn-session-start-expired` — by the score rule a note does not lower the level; it is no longer presented as complete.
Still presented as complete: `rn-ios-crash-report-destroyed` — KSCrash finds a destroyed report and counts nothing, so
no SDK can report it (`KNOWN_REMAINING`). The false lows are real limits: two Node probe batches whose frames have no
source map (`artifact_missing`), and recovered native reports without any event before them. Before, a sample rate set
**after** a session was received also lowered it (`server_sampling_excludes_session`); that false low is gone.

What this calibration is not: the batches are real SDK output, but the losses are reproduced on them by the documented
mutation, not observed in production. 18 cases measure the rule against known situations; they do not estimate how
often each situation happens.

## Not done, or not verified

* `corrupt_dropped` of the Rust mobile core's queue (core on) is not reported: reading it needs a new native API.
* A destroyed iOS crash report stays invisible (above).
* Late evidence is followed by trace id only; a late request-id or digest match is found by a reader's graph, not
  stored until one of the errors is examined again.
* The batch's `sent_at` is not stored, so clock offset and device queueing cannot be separated exactly.
* Staging data for the SNK clock warning was not read.
* The dashboard's session timeline still has its own "complete" verdict (`lib/coverage.ts`); the issue page shows
  the server's block. Moving the timeline panel to the server's block is G15's.
