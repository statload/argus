# ADR 0014 — Coverage scoring and the reproduction recipe

Status: accepted · 2026-11-13 · Scope: P3 F8 and F9 (also F6, F7, F12) · RFC §17, §18
Builds on ADR 0004 (tenant isolation), ADR 0007 (verdicts), ADR 0008 (triage, untrusted evidence), ADR 0010 (handoff),
ADR 0011 (causal graph), ADR 0012 (commit data)
Code: `crates/server/src/coverage/` (`model`, `linkage`, `load`, `api`), `crates/server/src/repro/` (`sanitize`,
`distill`, `build`, `markdown`, `api`), `crates/storage-postgres/src/coverage.rs`, migration `0015`
Contract: `docs/protocol/repro-v1.md` + `repro-v1.schema.json` · Proof: `crates/e2e/tests/coverage.rs`,
`crates/e2e/tests/repro.rs`, unit tests next to each module

## The two questions

1. **How much of the truth was observed?** Every answer already carried free-form `coverage`, `warnings` and
   `truncated`. A reader — a person or an agent — could not tell a confident picture from a partial one without
   reading every sentence, and two answers about the same issue could word the same gap differently.
2. **How would somebody try to reproduce this?** The session timeline holds what the user did; nobody had turned it
   into steps, and nothing said how far such steps can be trusted.

Both are about the same thing: stating what the evidence is worth before anyone builds on it. So they share one
vocabulary (`high | medium | low`) and one implementation.

## Part 1 — the coverage model (F8)

### Decision

One assessment, computed the same way for an issue (its sample events), one event or one session. It has **eight
independent dimensions**. Each has a **status** — `complete`, `partial`, `missing`, `unknown`, `not_applicable` — the
**evidence** for that status, the **gaps** it found, and a fixed sentence on what the dimension means for conclusions.

| Dimension | What is judged | From |
|---|---|---|
| `symbolication` | In-app frames resolved through the exact build's artifacts, per runtime of the investigation (the focus errors, and errors of other runtimes the causal graph links to them) | `error_events.derived`, per-frame status |
| `backend_linkage` | Client requests of the session that have a matching backend handling; for a server-side failure, whether a request or job is linked to it | the causal graph engine (below) |
| `telemetry_loss` | Drops the reporting runtime reported, by reason; server quota and sampling drops while the evidence was received; whether the session was sampled at all | newest `sdk.health` report per runtime, `ingest_drops`, the project's sample rates |
| `delivery` | Events delivered long after they occurred, crash reports recovered by a later run, `crash_context.uncertain`, a clamped or fast client clock | `occurred_at` vs `received_at`, the time the client sent, the crash context |
| `timeline_window` | Whether what preceded the failure is still there: retention, the examined limit, and what the SDK's flight recorder kept and evicted (its `recorder` account on the failing event, ADR 0015; the default ring size only for SDKs that send none) | the session's events before the failure |
| `identity` | Identified or anonymous; subject deletions executed since the issue was first seen. Never the subject | `sessions`, `deletion_requests` |
| `build_identity` | Release, artifact set and its state, commit data and whether its range is complete | the event, `artifact_sets`, ADR 0012 data |
| `instrumentation` | What the runtime says it cannot see (`unhandled_rejection: not_covered`, no native crash capture, no durable spool) | `capabilities` of the newest health report |

`not_applicable` is a real answer: a server runtime has no session and no subject; Node reports its own source
locations, so no artifact applies; a session without an error has no stack.

### The score is a lookup and a minimum

The requirement was an explainable ordinal, not an opaque number. So:

* Every gap the model can report has a **code** and is listed in one table (`coverage::model::GAP_RULES`, returned
  in every answer as `data.rules`). The table fixes, per code, how far that gap **caps** the score.
* **`score.level` is the lowest cap among the reported gaps; with no capping gap it is `high`.**
* `score.lowered_by` lists the gaps that cap below `high`, ordered by cap and then by dimension order (the order of
  the table above, which is the order of how much a gap of equal cap limits conclusions).
* `score.notes` lists the gaps that cap at `high`: they are said and do not lower anything.

Nothing is weighted, averaged or tuned. Changing how much a gap matters is a one-line change to the table and a test
(`the_gap_table_is_consistent`) names the invariants: only the three "there is nothing to read" gaps make a score
`low`; what a runtime cannot see and who the user was never lower it.

| Cap | Gaps |
|---|---|
| `low` | `no_sample_event`, `artifact_missing` (no in-app frame resolved), `report_unsupported` |
| `medium` | symbolication: `frames_partially_resolved`, `not_processed_yet`, `no_in_app_frames`, `linked_runtime_unsymbolicated` · backend linkage: `failed_request_without_backend_handling`, `failed_request_not_propagated`, `requests_without_backend_handling`, `broken_chain`, `linkage_not_fully_examined` · telemetry loss: `session_not_sampled`, `sdk_sampled_out`, `sdk_spool_eviction`, `sdk_rejected_by_server`, `sdk_other_drops`, `server_sampling_excludes_session`, `server_quota_drops_in_window` · delivery: `crash_context_uncertain`, `clock_clamped` · timeline: `timeline_expired`, `no_session`, `no_events_before_error` · build: `no_build_identity` |
| `high` (note) | `premapped_unverified` · `requests_without_trace_context`, `no_trace_context`, `no_inbound_request_observed` · `sdk_before_send`, `no_sdk_health_report` · `late_delivery`, `crash_report_recovered`, `clock_ahead` · `timeline_limit`, `ring_limited`, `bundle_truncated` · `anonymous_session`, `subjects_deleted` · `no_release`, `no_artifact_set_id`, `artifact_set_not_ready`, `no_commit_data`, `commit_range_incomplete` · `capabilities_not_reported`, `capability_limited` |

Why these caps:

* **Low only where the place of the failure is not known.** Without a resolved stack nobody can say where in the
  code the failure is; everything else is context around a known place.
* **Medium where part of what happened is known to be unobserved**: a request with nothing behind it, events the SDK
  or the server dropped, a timeline that is gone. Conclusions hold for what was seen; absence proves nothing.
* **A note where the evidence is intact but a caveat applies**: a late report is complete; an anonymous session is
  still a session; a third-party request was never going to be linked; missing commit data limits suspect commits,
  not the observation. `no_sdk_health_report` is a note on purpose — SDKs report health only when a counter changed,
  at most every five minutes, so a short healthy session is silent. Capping on silence would make `medium` the
  default and the word meaningless; the gap is still listed, with "a silent client is not a healthy client".

`high` means *no known gap limits conclusions*. It does not mean the picture is complete: loss that nobody reported
cannot be seen, and every coverage answer says so.

### Backend linkage is the causal graph's answer

ADR 0011 already decides when a request has a backend handling (`trace_parent`, `request_id_echo`) and which gaps
exist (`no_backend_handling`, `request_not_propagated`, `missing_parent`, …). A second query answering the same
question differently would be a second opinion. So `coverage::linkage` loads the failing event and the session's
newest 30 client requests as one neighbourhood through `causal::load`, builds the graph with `causal::graph`, and
counts a request as linked exactly when a `triggered` edge leaves it. The gaps it reports are the graph's own
messages, and the `hops` of the causal chain above the failure are copied from the graph's analysis.

Status rule: requests that carried trace context (or a request id), plus failed requests without it, are
*considered*; requests to hosts that are not propagation targets and went fine are a note. All considered linked →
`complete`, none → `missing`, otherwise `partial`. A cut examination is never `complete`.

**Not propagated is not "handling missing".** Since ADR 0011 addendum 1 every client request carries ids, and a
request whose ids were not sent says so (`attributes.trace_propagated: false`); the graph reports a failed one as
`request_not_propagated`, not `no_backend_handling`. Coverage keeps the two apart, each with the graph's own
sentence:

| Gap | What it says | Cap | Remedy |
|---|---|---|---|
| `failed_request_without_backend_handling` | The ids travelled with the request; a backend could have answered and none did | `medium` | instrument the service, or find why its telemetry was dropped or sampled out |
| `failed_request_not_propagated` | The ids never left the runtime; nothing could ever be linked | `medium` | add the host to the SDK's trace propagation targets — or nothing, for a third party |
| `requests_without_trace_context` | Requests that were not propagated and did **not** fail | note | none needed |

The cap of `failed_request_not_propagated` was decided on what a reader can conclude, not on whose fault the gap is:
a failed request sits on the path to the failure, and in both cases nothing is known about what happened behind
it. That it is expected for a third party does not make the missing half of the story observed. A request that was
not propagated and went fine stays a note: its other half is not needed to read the failure. An SDK older than the
flag sends such a request without ids; it is counted the same way.

### Telemetry loss: who dropped, and whether it was this session

* SDK counters are cumulative per runtime; the newest report of each runtime of the session is read. Reasons are
  grouped into classes (`sampled_out`; `overflow_*` / `ttl_expired` / `spool_error`; `rejected:quota_exceeded` /
  `rejected:sampled`; `before_send`; other). Reason names are client-supplied: only plain tokens are shown.
* Server-side **sampling is deterministic per session** (wire-v1 §12), so whether the project's sample rates drop a
  kind for *this* session is computed, not guessed (`server_sampling_excludes_session`). Sampled drops of other
  sessions are therefore not this session's loss. It is judged with the project's **current** settings.
* Server-side **quota** drops are per project and minute: they cannot be attributed, and are reported as such.

### One implementation, every surface

* `GET …/issues/{issue}/coverage`, `GET …/events/{event_id}/coverage`, `GET …/sessions/{session_id}/coverage`
  (document `argus.coverage` v1 in `data`), MCP `get_coverage`.
* **Investigation bundle**: `coverage.model` holds the compact model (score, status and summary per dimension, where
  the full document is), and the capping gaps are appended to `warnings`. It is in the envelope's `coverage`, not in
  `data`: the byte budget trims `data`, and the model describes the evidence, not the size of one answer. A trimmed
  bundle adds the note `bundle_truncated`.
* **`get_event` and the session timeline** keep every key they had and add `coverage.dimensions` for the dimensions
  that the returned rows decide on their own (symbolication and delivery of an event; delivery and identity of a
  timeline page) and `coverage.full`, the path of the full assessment. They do not compute the whole model: it needs
  the session and the graph, and these two calls are made in loops.
* **Handoff**: `coverage.completeness` is the bundle's model; `strength.level` is **derived** from the symbolication
  status by `coverage::model::handoff_strength` (`complete` → `strong`; `partial` or `not_applicable` → `partial`;
  `missing` or `unknown` → `weak`) — the same function of the same counts, so the two cannot disagree. A strong
  handoff can still rest on a partial picture; `strength.coverage_score` says which.
* **Triage agent**: it reads the bundle, so it sees the model; the system prompt explains it (`PROMPT_VERSION` 4).
  Output validation uses it: a `high` confidence hypothesis is lowered to `medium` (flag
  `confidence_capped_missing_coverage`, field `coverage_limits`) when a supporting reference rests on a dimension
  that is `missing`.

  | Reference kind | Rests on |
  |---|---|
  | `frame:`, `source:` | `symbolication` |
  | `edge:`, `trace:`, `dep:` (ADR 0016) | `backend_linkage` |
  | `session:` | `timeline_window` |
  | `commit:`, `artifact_set:` | `build_identity` |
  | `event:`, `issue:`, `release:`, `operation:` | nothing: they name stored facts |

  Feature flag findings (ADR 0015) have no reference kind of their own: they are cited through `issue:`.

  The statuses are read from the envelope's own `coverage`, never from `data`, so captured text cannot set them, and
  once a dimension is missing in a run a later tool result cannot take that back.

### Backward compatibility

No existing field changed meaning or disappeared. Existing warning sentences are untouched (the model reuses the
facts, not the wording); new warnings start with `coverage (`. `crates/e2e/tests/coverage.rs::the_envelope_stays_what_it_was_with_the_model_added`
pins the key sets. The handoff schema grew additively (`strength.symbolication`, `strength.coverage_score`,
`strength.rule`, `coverage.completeness`, `test_expectations.reproduction`); `schema_version` stays 1.

### Cost

An issue assessment is about ten bounded reads plus one causal neighbourhood (at most 90 lookups, 2000 events). The
bundle now loads a second neighbourhood next to the one of its causal summary; the handoff assesses twice (bundle,
recipe). Not measured under load — see "Not verified".

Migration `0015` adds one partial index, `events (tenant, project, runtime_id, occurred_at DESC) WHERE kind = 'health'`:
a server runtime has no session, so its health reports are found by runtime id. Health reports are a few rows per
runtime and hour.

## Part 2 — the reproduction recipe (F9)

### Decision

`GET …/issues/{issue}/repro[?session=&format=json|markdown]`, `GET …/sessions/{session_id}/repro`, MCP
`get_repro_recipe`, `argus repro <issue>`: one versioned document (`argus.repro` v1) distilled from **one failing
session**. It is a recipe, **not a deterministic replay**, and says so in the document, in the Markdown and in the
skeleton.

* **Steps** come from navigation, lifecycle, network-state, domain (`track`, operations) and network events before
  the failure, oldest first, each with the `evidence_ref` of the event it came from. An operation's result is folded
  into the step that started it.
* **De-noising is conservative.** Consecutive repeats are one step with a count. A request that succeeds three times
  or more is a poll. A request is **dropped only when provably unrelated**: a `GET` / `HEAD` outside any operation
  that the causal graph saw completing on both sides without a failure, sharing no trace, operation or request id
  with the failure. Everything else is kept and labelled `linked_to_failure` or `not_linked_to_failure` — because a
  step that set up state leaves no identifier on the failure it enabled. What was dropped is counted and referenced.
* **Which session.** For an issue: of its newest three failing sessions inside the timeline retention, the one whose
  timeline yields the most distinct steps (the newest on a tie), or the one named with `?session=`.
* **Variation.** The other failing sessions are reduced to step keys (kind + name, not order or count). A step of
  the recipe is `common` when every compared session has it, `incidental` otherwise. Common is not necessary and
  incidental is not irrelevant; three sessions prove neither, and the document says that too.
* **Expected behaviour** is stated only when the evidence carries it: the failing operation completed earlier in the
  same session. Otherwise `not_derivable`. Completion statistics per operation (F4) do not exist yet; when they do,
  this is the field they fill.
* **Environment** has a slot for everything a reproduction needs. What the SDKs do not capture is a slot that says
  `not_captured`: feature flags, locale, timezone, browser name and version, network state changes (unless a
  `lifecycle` event named `network.*` is present — then they are steps and listed).
* **No usable recipe** is a first-class outcome (`status: no_usable_recipe`, `reason`): no session, an expired or
  empty timeline, a server-side failure, a session without an error. The failure itself is still described.
* **Test skeleton**: for web, Playwright-style pseudocode in which every step is a comment with a TODO; for mobile, a
  manual checklist. Plain text, never executed, and labelled so. No dependency was added.

### Confidence

The same ordinal as the coverage score, by fixed rules: start from the coverage level of the failing session; cap at
`medium` for a single sample; cap at `low` when no step is common to the compared sessions, when one step or none
precedes the failure, or when there is no usable recipe. Every cap is a sentence in `confidence.reasons`, followed by
the coverage gaps that lowered the base (missing steps due to sampling, an unlinked backend, …). The compact coverage
model is embedded under `confidence.coverage`.

### Privacy

A recipe is meant to be pasted into a ticket or handed to an agent, so it is held to a stricter rule than an
investigation (`repro::sanitize` is the only gate for captured text):

* **No attribute value is ever copied.** From an event the recipe takes route shapes, event names, the HTTP method,
  host and status, and attribute **key names** (skipping keys the ingest scrubber treats as sensitive). Data
  requirements are derived from those: "a value for `:id` in `/listings/:id/offer` that exists", "valid input for the
  operation `offer.submit`: the app recorded `listing`".
* Routes are normalised again (query and fragment removed, id-like segments → `:id`), whatever the SDK did.
* Every copied string is scrubbed again with the ingest rules (e-mail, JWT, bearer, card, phone, TCKN), put on one
  line, and stripped of backticks and angle brackets, so it cannot act as Markdown, HTML or code.
* The exception message keeps its shape and loses its values: every word containing a digit becomes `‹value›`.
* No subject id, no session attribute, no key or credential. "Signed in" is stated, never who.
* Fields built from captured text are listed in `untrusted.fields`, as in the handoff.

Residual risk, stated in the contract: free text without digits (a name inside an exception message, a custom event
name that embeds user data) is not recognisable and can remain. Event names and exception types are the
application's own strings.

### Handoff

`test_expectations.reproduction` carries the recipe's `status`, `confidence`, step count, first and last step and its
`ref` — a link and a summary, not a copy. `known_inputs.preceding_events` stays for compatibility.

## Not verified

* **No load measurement.** The extra reads of the bundle and the handoff were not timed; the index of migration
  `0015` was not measured against ingest.
* **Only synthetic sessions.** Every e2e session is hand-built JSON through real ingest. No recipe was followed by a
  person or an agent to see whether it reproduces anything, and the skeleton was never run.
* **Real SDK health reports** were not used: the tests send the documented attributes by hand. Whether a real browser
  or device reports often enough for `telemetry_loss` to be more than `unknown` in practice is not known.
* The score rules are a judgement, tested for internal consistency only. Whether `medium` is too common in real
  projects (third-party requests are a note for that reason) has to be seen on real data.
* Server sampling is judged with current settings; a rate changed since the events arrived is not noticed.

## What would make it better (not done)

SDK changes, owned elsewhere: capture feature flags and experiment variants (F10) into a `flags` context; send
`ring_size` in the health report (only `ring_depth` is sent, so the ring bound is the documented default); emit
`lifecycle` events `network.online` / `network.offline`; send browser name and version, locale and timezone in
`device`; send a health report at session end and with every error, so a short session is not silent.

Done since (ADR 0011 addendum 1): the SDKs stamp an error with the trace and span id of the request it came from.
The recipe uses it — `failure.request.linked_by: error_span` names that request ahead of any other failed one.

## Addendum (2026-11-14) — limits, drop reasons, settings in force, calibration

ADR 0029: every surface carries one `limits` block (`known_complete` false whenever a dimension is unknown or a note
says evidence is gone); every SDK drop reason has a class and an unknown one is loss; server sampling is judged with
the settings in force when the evidence was received (the "Not verified" line about current settings is closed);
retention and deletion inside a session are said (`session_partly_expired`, `telemetry_expired`); the score was
calibrated on 18 cases from recorded batches (false high 6 → 2 of 9, presented as complete 6 → 1 of 9).
