# ADR 0035 — Grouping version 2: which failure it was, not only where; per-project version and the v1 → v2 transition

Status: accepted · 2026-11-14 · Owner's decision of 2026-11-14 ("do it as recommended": errors of the same type that are
really different must not merge into one issue) · Supersedes the stack rule of ADR 0005 (the rest of ADR 0005 stands)
· Migration 0029 · Code: `crates/domain/src/fingerprint.rs` (`compute_version`, `Hints::of_event`),
`crates/storage-postgres/src/{errors.rs,grouping.rs,regressions.rs,query.rs}`, `crates/worker/src/process.rs` (`group`),
`crates/server/src/grouping.rs`, `apps/dashboard/src/pages/IssueDetailPage.tsx` · Tests:
`crates/domain/src/fingerprint.rs` (unit, incl. `v1_hashes_are_frozen`), `crates/symbolication/tests/grouping_replay.rs`
(the replay below), `crates/e2e/tests/grouping.rs` (transition), `crates/e2e/tests/security_isolation.rs` (routes, table)
· Protocol: `docs/protocol/grouping-v2.md`

## The problem

Version 1, with a stack, identifies an issue by the error type and the frame signatures (ADR 0005); the message joins only
when there is no type. The full-stack matrix on a real phone (`docs/evidence/fullstack-device-2026-11-14/`, scenario
`grouping`) and the SNK integration showed what that costs:

* tRPC handlers are anonymous: every frame of the app reads `backend.mjs` without a function name, so a Postgres
  statement timeout (57014), a unique violation (23505) and a lost connection (57P01) were one issue titled "statement
  timeout"; `flaky.ping` and `cache.read` shared another.
* different `new Error(...)`s thrown in one function were one issue (the line number is deliberately not part of the
  signature).
* (already fixed in the SDK, holds end to end — see the replay) every `TRPCClientError` on the phone was one issue; the
  client now sends `fingerprint: ['trpc', path, code]`, tRPC validation errors group per procedure.

## Version 2 (what feeds the hash)

With a stack, in this order: `type:` → `provisional` → **`code:`** (the event's `error_code`) → **`msg:`** →
**`procedure:` / `route:`** (only when no frame names its code) → `frame:`… → `platform:`. Stackless errors and
application-chosen `fingerprint`s are grouped exactly as in v1.

* **`msg:`** is the message of the innermost cause that has text: where the failure started (the driver's own error
  under the ORM / tRPC wrappers that copy its text, sometimes with values added). Left out: JavaScript engine errors
  (`TypeError`, `ReferenceError`, `RangeError`, `SyntaxError`, `URIError`, `EvalError`, `InternalError`), whose wording
  differs per engine for one bug, and a wrapper whose message is a copy of such a text.
* **The stack template** (`stack_message_template`): v1's template (first line, URL / UUID / hex / scrubbed tags /
  quoted text / decimals / long numbers replaced), then **every value is one `<v>`**: what the first pass replaced and
  any token with a digit in it (`ORD-77A`, `3f2a9c1e`, `#3`, `30000ms`, `12.5s`, `10.0.3.17:5432`), whatever its kind.
  The frames already say where; the message only has to say which failure.
* **`procedure:`** (`attributes.procedure_path` of `@getargus/node`'s tRPC integration, not when `procedure_type` is
  `unknown`: a path the client made up) or else **`route:`** joins when no in-app frame has a real function name
  (library frames only, `<anonymous>`, `Server.<anonymous>`, Hermes `?anon_…`). A named frame identifies the code: a
  shared helper failing under ten procedures stays one issue.
* **Provisional frames**: a bundle file named only by a content hash (`.expo-internal/<32 hex>`, one per OTA update) is
  `<bundle>`, so one bug in two OTA updates is one provisional issue (two in v1).

The hash is SHA-256 over a constant salt (`"v1"`, unchanged) and the components. The salt is not the version: the
components are self-describing, so where v2 adds nothing (stackless errors, custom keys, an engine `TypeError` without
an error code) the v2 hash IS the v1 hash and the event stays in its issue across the switch. v1's rules are frozen:
`v1_hashes_are_frozen` pins hashes computed by the code before this change.

`title` and `culprit` are display only and never feed the hash (G17 cleans titles on subject deletion: the hash stays).

## Measured: v1 against v2 on recorded and reconstructed batches

`cargo test -p argus-symbolication --test grouping_replay -- --nocapture`: each event goes through ingest validation and
scrubbing (`prepare_event`), normalization, symbolication without artifacts and both rule sets, and is compared with the
truth — which failure it really was. *Over-merged*: failures beyond the first in one issue. *Over-split*: issues beyond
the first for one failure. The numbers are pinned in the test.

| Set | Source | Events | Failures | Issues v1 → v2 | Over-merged v1 → v2 | Over-split v1 → v2 |
|---|---|---|---|---|---|---|
| node backend + BullMQ worker of the full-stack matrix (pg, redis, partner HTTP) | recorded | 53 | 17 | 12 → 17 | 5 → 0 | 0 → 0 |
| phone: tRPC client errors, SDK before the fingerprint fix (evidence android #11) | reconstructed | 20 | 10 | 1 → 10 | 9 → 0 | 0 → 0 |
| phone: tRPC client errors, current SDK (`['trpc', path, code]`) | reconstructed | 20 | 10 | 10 → 10 | 0 → 0 | 0 → 0 |
| phone: different app errors thrown in one function (evidence android #10) | reconstructed | 9 | 4 | 1 → 4 | 3 → 0 | 0 → 0 |
| web: one TypeError in Chrome / Safari / Firefox wording | reconstructed | 5 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| ios: one failure, the OS's message in three device languages | reconstructed | 4 | 2 | 1 → 4 | 1 → 0 | 0 → **2** |
| node: ids, numbers, quoted values in the message | reconstructed | 12 | 4 | 2 → 5 | 2 → 0 | 0 → **1** |
| node: HTTP statuses 503 / 404 from one call site | reconstructed | 3 | 2 | 1 → 1 | 1 → **1** | 0 → 0 |
| android: the same Java crash in two releases (line 25 / 31) | reconstructed | 2 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| ios: native crash, system frames on top, fault address differs | reconstructed | 3 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| ios: native wrappers (`RCTFatalException`) of two different JS crashes | reconstructed | 3 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| node: `captureMessage` with a stack, two messages from one function | reconstructed | 3 | 2 | 1 → 2 | 1 → 0 | 0 → 0 |
| android Hermes: one bug in two OTA updates, not yet symbolicated | recorded (`fixtures/hermes`) | 2 | 1 | 2 → 1 | 0 → 0 | 1 → 0 |
| android Hermes: the same two, symbolicated (App.tsx:95 / :100) | reconstructed | 2 | 1 | 1 → 1 | 0 → 0 | 0 → 0 |
| node: tRPC unknown procedure, SDK 0.7.0-rc.1 and before (message quotes the path; library frames, and stackless) | reconstructed | 9 | 1 | 4 → 4 | 0 → 0 | 3 → 3 |
| node: tRPC unknown procedure, current SDK (`['trpc', 'unknown_procedure']`; library, bundled, no frames) next to an app's own `NOT_FOUND` | reconstructed | 20 | 2 | 2 → 2 | 0 → 0 | 0 → 0 |
| every error / crash of the wire-compat SDK batches (node / RN 0.3–0.6) | recorded | 17 | 8 | 8 → 8 | 0 → 0 | 0 → 0 |
| **all** | | **187** | **70** | **52 → 75** | **22 → 1** | **4 → 6** |

Sources. *Recorded*: `fixtures/grouping/backend-capture.json` — what `@getargus/node` really sent for the failures of the
full-stack backend and its BullMQ worker against real Postgres 18, redis-server, a partner HTTP stub and BullMQ
(`scripts/grouping-replay/capture-backend.mjs`, every call 2–3 times, the label of the call is the truth); the
wire-compat batches; the Hermes stacks of two OTA updates. *Reconstructed*: `fixtures/grouping/cases.json` — the device
runs kept titles, types and frames but not the raw batches (the matrix records ids only), so those sets rebuild the
events from the evidence (`docs/evidence/fullstack-device-2026-11-14/run-*.json`, the G6 matrices) and from the case
list of this task (ids, locales, engines, releases, system frames, native wrappers). The evidence of the crash / BullMQ /
Next / capacity matrices holds counts and titles only; no further raw batch was found in the repository.

What splits and why (v2 is right): the three Postgres failures, `flaky.ping` / `cache.read`, the partner's 503 / reset /
timeout (innermost causes `quote service answered <v>`, `other side closed`, `The operation was aborted due to timeout`),
the app errors of one function on the phone (offline burst / payment / job exhaust / job stall), two `captureMessage`
texts from one function. What stays one (v2 is right): `flaky upstream (attempt 1..3)`, `mail relay busy (attempt n)`,
`order of n rejected for [email]` with `listing n has 0 left`, `fs offline error #1..#5`, one id in four formats, one
duration in three units, one TypeError in three browsers, the Java crash in two releases, the native crash with
different fault addresses.

Where v2 is wrong, measured, kept:

* **Over-split, 2 — localized text.** An app error carrying the OS's localized message (`NSError.localizedDescription`)
  is one issue per device language. Nothing in a message says it is localized; the app's `fingerprint` (or its own
  error code: `code:` joins) is the way out.
* **Over-split, 1 — an unquoted value without digits** (`User ali not found` / `User veli not found`). Quoted values,
  ids, numbers and scrubbed data are values; a bare word is text.
* **Over-split, 3 — a tRPC path no procedure has, from an SDK up to 0.7.0-rc.1, without a stack.** tRPC's
  `No procedure found on path "<path>"` is one issue with a stack (the quoted path is a value), but a stackless event
  is grouped by its name, `trpc.<path>`: one issue per path a client asked for. Measured, kept on the server; the SDK
  since 0.8.0 sends `fingerprint: ['trpc', 'unknown_procedure']`, message `unknown procedure` and the path only as
  `requested_path` (the second tRPC set: one issue whatever was asked, with library, bundled or no frames, and the
  app's own `NOT_FOUND` from a real procedure stays apart).
* **Over-merged, 1 — status codes from one call site** (`answered 503` / `answered 404`). "Every token with a digit is a
  value" is what keeps ids, counters, ports and attempts from splitting; v1 merged these too. An HTTP client that wants
  them apart sends the status as `error_code`.

## Versions per project and the transition

* **Setting with history.** `project_grouping_versions` (migration 0029) records every choice; the newest wins; no row =
  `GROUPING_VERSION` (2). The migration gives version 1 to every project that has v1 issues and nothing to the others:
  a fresh installation, a new project and a project without issues start at v2; staging keeps v1 until someone
  switches. `GET/PUT /api/v1/projects/{project}/settings/grouping` (read / admin; the switch is in the audit log as
  `project.grouping_version.update`). Switching back is allowed.
* **Events keep their version.** `error_events.grouping_version` is written when the event is grouped; reprocessing (a
  late artifact, a demoted native wrapper, `argus reprocess`) groups it again with the same version, so a switch never
  moves old events. An event grouped before 0029 counts as version 1. Only an event never grouped takes the project's
  current version.
* **Continue or split.** When a v2 fingerprint is seen for the first time and the same event's v1 fingerprint has an
  issue P:
  * P **continues** under the v2 fingerprint when P was about this failure: the event that opened P (its earliest
    retained occurrence, which gave P its title) has this v2 fingerprint too. With no occurrence retained, the first v2
    fingerprint to arrive continues P. An issue that never merged two failures just keeps going — same id, comments,
    triage, fix attempts.
  * otherwise the failure is **split** into a new issue S with `predecessor_id = P`. S inherits P's state, `resolved_at`
    and `resolved_in_release`: an open P stays the issue that was announced (no `new_issue` alert, no automatic triage for
    S); a resolved P stays resolved in S, so this occurrence regresses S exactly when it would have regressed P, as one
    `regression` alert naming `split_from: P` — and P is set `regressed` as well, so P's fix verification sees the
    recurrence it would have seen under v1.
  * The decision is serialized on P's row; the anchor rule makes it independent of arrival order.
* **Lineage is visible**: the issue detail carries `grouping_version`, `predecessor` and `successors` (dashboard: "Split
  from #P" / "split into #S…"; MCP `get_issue` returns the same document).

Consequence, accepted: a failure v1 had merged into P that appears for the first time after the switch gets no
`new_issue` alert either — v1 would not have announced it; it is visible as a split of P.

## What else reads fingerprints or issue identity

| Feature | Change |
|---|---|
| Regression detection (`maybe_regress`) | none; a split inherits the state it applies to (above) |
| Release health / verdicts (G13, ADR 0007 / 0030) | `seen_before` and the baseline release's counts of a split include its predecessor's: a failure that was there before, counted on P, is not "introduced" in the release that first shows S |
| Fix verification | unchanged per issue; a split's regression regresses the predecessor (above); S has no own `fix_baseline` |
| Alert rules | `new_issue` is not sent for a split; `regression` carries `split_from` |
| Automatic triage | follows the alert triggers: not started for a split of an open issue |
| Flood caps (G17, ADR 0034 §1) | the gate asks the same question `assign_issue` answers (`errors::creation`, under the fingerprint's creation lock): joining an existing issue or **continuing** the v1 issue takes no unit; a **split** is a created issue and takes a unit of the subject's and the project's hour like any other, so a switch on a busy project cannot open issues without bound; over a cap it is held (`flood_window`, with its `grouping_version`) and joins the issue its fingerprint opens later (`release_held` also on a continuation). A held split never sends the hour's `flood` alert (`flood::admit_split`): under v1 the same event would have joined its issue and opened nothing. The hour is still recorded as tripped, and a held new issue of the same hour still sends the one alert (`e2e grouping.rs::a_split_takes_a_flood_unit_but_alone_never_sends_the_flood_alert`) |
| Causal graph, flags, impact, handoff, repro, MCP, dashboard list | keyed by issue id: unchanged; a split starts its own history |
| Native wrapper vs JS error (G6) | the demotion reads exception types and the process run, not fingerprints: unchanged. A native `RCTFatalException` that does stay an issue (its JS event was lost) now groups by the JS message it carries (2 issues for 2 JS crashes, 1 in v1 when the frames agreed) |
| Monitor, dependency, flow / signal issues | own keys and own `grouping_version` (0, −2, −1); `fingerprint::compute` is not involved: unchanged |
| Merge / split UI | none exists (`merged_into` is only the provisional alias) |
| Subject deletion (G17, ADR 0034 §2) | the hash is stored and never recomputed; the title / culprit of an event are derived with the event's own grouping version (`subject_text::texts_of`); a continued v1 issue, its v2 fingerprint (`msg:` naming the person) and the issue split from it are each cleaned (`e2e security_deletion.rs::a_deleted_subject_is_cleaned_from_v2_fingerprints_continued_and_split_issues`); `procedure:` is a text component like `route:`. A v2 stack hash depends on the message: an event whose stored message were rewritten and then reprocessed would get another hash — deletion removes the subject's events instead of rewriting them |
| Artifact quota (G17, ADR 0034 §3) | reprocessing after a re-upload of an evicted build is a `process_event` job like every reprocess: the event is grouped with its stored version |
| Scrubbing rules | a change of the ingest scrubber changes v2 templates of NEW events only where it replaces a token without digits (scrubbed tags are placeholders, values with digits were `<v>` anyway) |

## Rejected

* **Always open a new linked issue under v2** (no continuation): every existing issue would get a twin on the first v2
  event — churn of ids, comments, triage and fix attempts for the large majority that never merged two failures.
* **Re-grouping old events into v2 on the switch**: rewrites history, counts and release verdicts that were reported;
  the per-event version keeps them as they were. A re-grouping tool stays open.
* **Status-like numbers (100–599) kept in the stack template**: splits small ids per value (`Order 123` / `Order 124`).
* **Line numbers or the column in the signature**: one issue per release for any edit above the line.

## Open

* Re-grouping tool for retained v1 events; manual merge / split.
* Localized OS messages and unquoted names (measured above): only the app's `fingerprint` / `error_code` helps.
* The issue title of a Zod validation error is still the first line of the message (`TRPCError: [` with SDKs before
  0.7.0-rc.1); the current SDK sends `Invalid input` + fields.
