# ADR 0011 — Causal graph: evidence of cause and effect, with its proof and its gaps

Status: accepted · 2026-11-13 · Scope: P3 F1 (RFC §7 correlation ids and clocks, §17 query contract, §18 triage) · Builds on ADR 0004 (tenant isolation), ADR 0008 (triage), ADR 0010 (handoff)
Code: `crates/server/src/causal/` (`rules.rs` every edge rule, `graph.rs` build + analysis, `load.rs` bounded loading, `api.rs` endpoints and summaries, `link.rs` the worker's examination),
`crates/storage-postgres/src/causal.rs`, migration `0011`, `crates/worker/src/process.rs` (job `link_causal`), `crates/mcp` (`get_causal_graph`), `crates/server/src/triage/` (tool + reference validation)
Proof: `crates/e2e/tests/causal.rs` (8 tests + 1 measurement; real ingest, worker, Postgres under RLS), unit tests in `causal/rules.rs` and `causal/graph/tests.rs`

## What existed before

An investigation showed events in time order: the session timeline, the span tree of one trace, the events of one
operation. The reader had to decide what caused what, and the only order on offer across a device and a server was
their wall clocks — which RFC §7 already says are not comparable. Nothing connected one issue to another.

## Decision

Build a graph over the entities of one investigation in which **an edge exists only because two stored events share an
identifier**, every edge says which identifiers, and the strength of an edge is fixed by the rule that produced it.

### 1. Nodes

| Type | What it is | Id |
|---|---|---|
| `error` | an `error` / `crash` event | `event:<id>` |
| `event` | any other event (domain, navigation, a `network` event without trace ids is `request`) | `event:<id>` |
| `request` | an outgoing request: a `network` event that carried `traceparent`, or a `client` / `producer` span | `span:<trace>:<span>` |
| `handling` | the handling of an incoming request: a `server` span | `span:<trace>:<span>` |
| `job` | one attempt of a queue job: a `consumer` span | `span:<trace>:<span>` |
| `span` | any other span — including one that was **never received** and is known only because an event names it as the span it ran in (`observed: false`) | `span:<trace>:<span>` |
| `operation`, `session`, `release` | context a failure is part of | `operation:<id>` … |

An SDK stamps every event recorded inside a span with that span's id **and its parent's**. That is what lets an error
whose span was sampled out still be attached one hop up.

### 2. Edge kinds and the rules that produce them

Strength is `proven` (identifiers recorded by the SDKs join the two directly), `inferred` (identifiers join them, but a
hop between was not observed), or `correlation_only`. The table is `causal::rules::RULES`; every answer carries it as
`data.rules`, and a unit test checks that each rule has exactly one kind and one strength.

| Kind (direction) | Rule | Strength | Fires when |
|---|---|---|---|
| `triggered` (request → handling) | `trace_parent` | proven | same `trace_id`, the handling span's `parent_span_id` is the request's `span_id` |
| | `request_id_echo` | proven | request and handling, in different runtimes, carry the same `request_id`, and that id matches exactly one request and one handling. Any other count: no edge, gap `ambiguous_request_id` |
| `enqueued` (span → job attempt) | `job_trace_parent` | proven | the attempt's `consumer` span continues the trace context carried in the job options; `basis.job` = `(queue_namespace, job_id, execution_id, attempt)` |
| `retried` (attempt n → n+1) | `job_attempt_identity` | proven | same `(queue_namespace, job_id, execution_id)`, consecutive attempt numbers. A redacted id is no identity (below) |
| `part_of` (member → container) | `span_id` | proven | the event carries the span's `trace_id` + `span_id` |
| | `span_nesting` | proven | span whose `parent_span_id` is the enclosing span (same trace) |
| | `request_id_local` | proven | event carries the `request_id` of exactly one request of the same runtime |
| | `operation_id`, `session_id` | proven | the id is on the event (session: failures only, so the session is context, not a hub) |
| `observed_in` (error → release) | `release` | proven | the reporting runtime's release |
| `caused_failure` (cause → effect) | `span_parentage` | proven | a failed span — or a span with an **unhandled** error in it — is the direct child of the span in which the other failure surfaced |
| | `span_parentage_unverified_hop` | inferred | linked by parent ids, but the source's own span ended ok / is unknown with only handled errors, or a span on the way up was not received, did not report a status, or ended ok |
| | `procedure_call` | proven | one request carried several calls (a tRPC HTTP batch): a failed call span (`attributes.procedure_path` P), a direct child of the request's handling, and the only client error of that request that names P. Other calls' failures are not causes of it (ADR 0025) |
| | `procedure_call_ambiguous` | inferred | as `procedure_call`, but several client errors of the request name P (the procedure was called twice in the batch): the path names the procedure, not the call |
| | `capture_cause_chain` | proven | two reports share `exception.capture_id` and the cause chain of one contains what the other threw |
| | `cause_chain_match` | inferred | the cause chain of one names the type **and** message thrown in the other, and both share a `trace_id`, `request_id` or `operation_id`; no capture id |
| `same_error_observed` | `capture_id` | proven, undirected | two reports of one thrown error with no cause chain to order them. The two are **one failure** in the analysis |
| | `capture_id_reference` | proven | an event's `attributes.capture_id` names an error report (BullMQ `retries_exhausted`) |
| | `error_digest` | proven | a client observation carries the `attributes.digest` of exactly one stored server-side report (Next.js) |
| | `error_digest_occurrence_unknown` | inferred | several server reports share the digest: it names the error, not the occurrence; the one closest in **server receive time** is linked |
| `preceded` | `temporal_adjacency` | **correlation_only** | two failures recorded next to each other by **one runtime**, in the same session or operation, that nothing else links. Order is that runtime's own `sequence` |

Rules that deliberately do not exist:

* **No rule reads two clocks.** Direction between runtimes comes from parent ids, echoed request ids, capture ids and
  digests. A handling that "starts" five minutes before its request is linked exactly as one that starts 10 ms after,
  and the disagreement is reported as a `clock_skew` gap on the edge (`basis.clock_skew_ms`, `basis.order_basis: "link"`).
* **Time inside one runtime is used twice, and only to refuse.** `preceded` (labelled correlation), and: a span that
  began after an error was recorded *by the same runtime* is not drawn as that error's cause.
* **A queue is a boundary.** A job attempt's failure does not travel to the request that enqueued it (that request has
  answered), and one attempt's error is not the cause of the next attempt's. `enqueued` and `retried` are provenance.
* **Same operation, same session, same trace are membership.** An error followed by `<operation>.failed` in one
  operation is `preceded`, not cause: the SDK does not record which error made the operation fail.

### 3. Reading the graph: failure units, root candidates, consequences

* A **failure unit** is one failure as far as the evidence can tell: a failed span with the failure events recorded
  in it, or a failure event in no span. Two reports of one error (undirected `same_error_observed`) are one unit.
* The **causal order** is the order of `caused_failure` and directed `same_error_observed` edges between units.
  Nothing else is walked — in particular never `preceded`, `part_of`, `triggered`, `enqueued`.
* For a focus event:
  * `root_candidates` — units upstream with no cause of their own, each with the strength of the best path to the
    focus (the weakest edge on it; a proven path is preferred over a shorter inferred one), the edges of that path,
    and `why_the_chain_ends_here`: the gap recorded there, or "no earlier failure is linked by any identifier: it is
    the earliest failure in the evidence, or its cause was not captured". If nothing is upstream, the focus itself is
    listed with `is_focus: true`.
  * `consequences` — units downstream (a backend failure and the UI errors it produced are one cluster, with direction);
    `same_cause` — other consequences of the same roots.
  * `unlinked` (`also_happened_unproven` in summaries) — every other failure that was loaded, with what it shares
    with the focus and its relation: `correlation_only` (a `preceded` edge joins it to the cluster),
    `another_attempt_of_the_same_job`, or `unproven`. For another runtime's failure `order_known` is false.
  * `origin` — the `triggered` / `enqueued` chain that started the work. Provenance, kept apart from causes.
* An issue's graph starts from its newest occurrences (default 3, max 5) and merges the readings.

### 4. Gaps: where the chain breaks, said out loud

Every gap is in `data.graph.gaps` (`kind`, `node`, `message`), the ones that explain the focus first in `warnings`,
and `coverage.hops.causal_chain` lists each hop above the focus with its strength and ends with `chain_ends` + reason.

| Gap | Meaning |
|---|---|
| `no_backend_handling` | "The browser request … has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out." A failed request that sent trace context and has no child and no request-id match |
| `request_not_propagated` | a failed request that carried no trace context (host not a propagation target, third party) |
| `missing_parent` / `span_not_received` | a parent id that was never received / a span known only from the events in it |
| `job_without_producer` | a job attempt without trace context in its options: what enqueued it is unknown |
| `job_identity_redacted` | the job's identity was replaced by the scrubber (see limits): its attempts are not linked |
| `ambiguous_request_id` | a request id that matches more than one request or handling |
| `clock_skew` | two linked runtimes disagree by more than 250 ms; order was taken from the link |
| `telemetry_dropped` | the session's SDK reported drops, or the server dropped events by quota / sampling while these were received |
| `timeline_expired` | the event is older than the timeline retention: only the error itself is left |
| `trace_truncated` / `graph_truncated` | a trace had more events than were loaded / the answer was cut to `max_nodes` |

An absence is reported as a gap only where the loader looked: inside a truncated trace "no backend handling" is
claimed only for requests whose children were fetched by id.

### 5. Bounded loading

`load::neighbourhood` follows identifiers from the focus events under a budget counted in lookups and events
(reader: 40 lookups / 1,500 events; worker: 12 / 600). Identifiers that can prove a link (trace, request id, capture
id, digest) are followed up to three steps; containers (operation, session) are opened for the focus events only and
only failures found in them are followed further. Per key: 400 events of a trace **failures first**, then the
ancestors those failures name are fetched by span id (≤ 6 rounds) and the children of failed requests once — so the
causal chain of a 5,000-span trace is loaded although the trace is not. A digest lookup is windowed ± 1 h on the
server's receive clock (a digest names an error, not an occurrence), and so is a capture id lookup (its reports come
from one process, close together). The answer is cut to `max_nodes` (default 200,
max 500; edges ≤ 3×) from the outside in: focus, its causes and consequences, then other failures, then context.
Whatever a budget cut is in `coverage.loaded.cut`, `coverage.output` and `truncated`.

### 6. Cross-issue links: incremental in the worker, counted at read

**Choice.** "Issue A is usually a consequence of issue B (n of m occurrences, proven by trace)" needs every
occurrence looked at, not the three a reader happens to open — so on-demand computation with a cache would count
only what somebody viewed. The worker examines each error occurrence once it is grouped:

* `group()` queues `link_causal { event_id }` with a delay (`causal_link_delay_secs`, default 30 s): the spans and the
  other runtimes' errors that prove a link arrive in other batches.
* The job loads the event's neighbourhood with the worker budget (proof-carrying identifiers only, no session
  context), builds the same graph a reader gets, and stores the error-to-error links the event takes part in — as
  effect **and** as cause, so whichever of two errors is examined later stores the link. Links run to the *nearest*
  unit that has an error report (`distance` = failed spans / requests in between).
* Stored: `causal_occurrences` (the occurrence was examined — the "m") and `causal_links`
  `(effect_event, cause_event) → (effect_issue, cause_issue, strength, rule, distance)`. Ids and rule names only.
  Correlation never reaches the table (`CHECK strength IN ('proven','inferred')`; the graph does not walk `preceded`).
* Idempotent: one row per event pair; re-examination (job retry, regrouping after symbolication) withdraws the links
  to events it saw and no longer links, moves rows to the event's current issue, and drops a link whose two ends
  became one issue. Rows live as long as the error events (30 days) and go with a subject deletion.
* Read: `issue_links` counts the rows of one issue through `(issue, observed_at)` indexes — newest 50,000 per side,
  `capped` says when — and reports per linked issue `occurrences`, `proven`, `inferred_only`, `rules`, a sample pair,
  `of_examined`, and `usually` (≥ 5 examined and more than half). No raw event is read.

The two join keys that live in the payload get partial expression indexes (`events_capture`, `events_digest`).
Correction (2026-12-30): under row level security these expressions never become index conditions, because `#>>` and
`left` are not leakproof. The capture lookup had no other bound and read every event of the retention (3.7 GB per
examination on an installation with 2.5 M events). What bounds both lookups is the receive-time window (§5).

**Bounded work per event:** at most 12 keyed lookups and 600 events, one transaction, a handful of row writes.
A lookup by event id carries the receive time (`causal::read_by_ids`): `events` is partitioned by it and no index
leads with the event id, so an id alone reads the primary key of the whole retention.

### 7. Surfaces

| Surface | What |
|---|---|
| `GET …/issues/{issue}/causal-graph[?max_nodes=&samples=]` | graph around the newest occurrences + `data.issue_links` |
| `GET …/events/{event_id}/causal-graph[?max_nodes=]` | graph around one event |
| both | `data`: `focus`, `summary`, `analysis[]`, `graph { nodes, edges, gaps }`, `issues`, `rules`; `evidence_refs` include every `edge:<id>`; `coverage`: counts by strength and kind, `hops`, `loaded`, `output` |
| bundle `data.causal` | the summary of the primary sample + `across_occurrences`; trimmed to root candidates under byte pressure |
| handoff `evidence.causal` | root candidates, consequences, unproven neighbours, labelled by strength (additive in v1; schema updated) |
| MCP `get_causal_graph { issue_id \| event_id, max_nodes?, samples? }` | the two GETs |
| triage tool `get_causal_graph { event_id?, max_nodes? }` | the same functions through `ReadCtx`; the issue is fixed by the run |

An edge id is the first 8 bytes of SHA-256 over `kind | from | to | rule`: stable across calls and load order, so an
`edge:` reference stored in a hypothesis can be found again in the graph of any event in the edge's `evidence_refs`.

**Reference validation (extends ADR 0008 §4).** `RefIndex` records every `edge:` reference a result returned and, for
each, whether Argus labelled it `correlation_only` (the label sticks once seen). In `output::validate` a
`correlation_only` edge is moved from `supporting_evidence` to `correlation_only_evidence`: it does not count towards
"at least one supporting reference" or towards `high` confidence, and a hypothesis whose only support is such edges
is dropped with the reason "temporal adjacency is not evidence of cause". Prompt version 2 tells the model so.

### 8. Hostile and broken input

Ids are strings from clients: parent cycles and self-parents end the walk (visited set, depth 64); a second event
claiming an existing span id is ignored; attributes read into the graph are a fixed, length-limited whitelist; the
indexed expressions are `left(…, 128)`. Labels and titles are captured text — the answers carry the untrusted
notice, the handoff lists the fields. Everything runs in `Db::tenant_tx` under FORCE row level security: another
tenant's events with the *same trace id* are not in the graph (e2e), and the two new tables have the tenant policy.

## What the engine refuses to conclude

* That A caused B because A happened first — in one runtime (`preceded`, never walked) or across runtimes (no edge).
* An order between a device event and a server event from their timestamps.
* That a root candidate is *the* root cause. It is where the stored evidence starts.
* That two failures are unrelated because no edge joins them. "No proven link" is listed as exactly that.
* That a request reached no backend because none is stored — the gap says "not instrumented, or dropped".
* Which error made an operation fail, when only the operation id joins them.
* That a job attempt's failure failed the request that enqueued it, or caused the next attempt's failure.
* Which occurrence of a server error a browser saw, when several share the digest (`inferred`, and it says so).
* That a redacted id is an identity, or that a request id shared by several requests identifies one.
* That an error handled in a span that ended ok made its parent fail (`inferred` at most).
* That "n of m" is the true share: the counts are lower bounds.

## Measured cost

Development machine (Apple silicon, Postgres 18 with `fsync=off`, release build, one worker with concurrency 4),
`cargo test --release -p argus-e2e --test causal -- --ignored --nocapture measure`:

| What | Result |
|---|---|
| Worker examination of one error occurrence (`link_causal`; 10-event trace, 300 occurrences measured alone) | p50 3.8 ms · p95 5.8 ms · max 8.6 ms; 4 lookups and 10 events loaded per examination |
| The same on a 5,000-span trace | 44 ms; 9 lookups, 404 events loaded (400 of the trace, failures first, + the 4 ancestors fetched by id) |
| Ingest of 3,000 events (300 chains: request, UI error, handling, backend error, 6 spans), then the queue until empty | 0.18 s ingest; 3.3 s for 3,602 jobs (3,000 `process_event`, 600 `link_causal`, 2 release evaluations) |
| `GET …/events/{id}/causal-graph`, 10-event trace, full HTTP round trip | p50 5.4 ms · p95 8.4 ms |
| `GET …/issues/{issue}/causal-graph` (3 occurrences + the counts over 300 link rows) | p50 20 ms · p95 37 ms |
| `GET …/events/{id}/causal-graph` on the 5,000-span trace (default 200 nodes) | p50 81 ms · max 696 ms (first call) |

So an error occurrence costs the worker one more job of a few milliseconds, bounded by the lookup budget whatever
the size of its trace; a reader pays for one bounded neighbourhood per focus event and an indexed count for the
cross-issue part. The machine was shared with other builds while this ran: read the numbers as an order of magnitude.

**The write cost of the two new partial indexes on `events` is not measured.** An attempt (200,000-row inserts with and
without them) ran while the machine's load average was between 12 and 26 from other builds; single runs of the same
statement ranged from 4 s to 87 s, so the result says nothing either way. What is known by construction: an event
without a capture id or digest gets no index entry and pays two predicate evaluations; an SDK error (which carries a
capture id) gets one entry in `events_capture`. This must be measured on a quiet machine before a high-volume
deployment relies on it (`scripts/bench-ingest.py` sends errors without capture ids and would not show it).

Not measured: production hardware, `fsync` on, concurrent ingest, 14 days of data.

## Limits (deliberately open)

The first two were closed at their source afterwards: see Addendum 1.

* **A browser error is linked to the request that failed only if it carries that request's ids.** The browser SDK does
  not stamp an error with the trace / span / request id of the `fetch` it came from; unless the application passes
  them (`captureException(err, { traceId, spanId })` or `requestId`), the request and the error are `preceded` —
  correlation. The backend side of the chain is still proven up to the failed request. SDK follow-up.
* **BullMQ `execution_id` is redacted about one time in ten.** It is `<job id>@<13-digit ms timestamp>`, and a 13-digit
  number that passes the Luhn check is replaced by `[card]` (wire-v1 §10). The engine treats a redacted id as no
  identity (`job_identity_redacted`) and draws no `retried` edge for it; the proven `enqueued` edge stays. Found by
  the e2e test; the fix belongs in the SDK's id format (or a scrubber exemption) and needs a protocol note.
* **Links are stored from what had arrived when the later error was examined** (30 s + queue delay). Telemetry that
  arrives later — an offline device, a span flushed minutes after — is not re-examined, so stored counts are lower
  bounds. The graph itself is computed at read time and sees late data.
* **Timeline retention.** After 14 days only the error projection is left: the graph is one node with a
  `timeline_expired` gap. Stored links survive as long as the errors (30 days).
* **Sampled-out spans.** One hop is recovered from the ids an error carries; a longer chain through unreceived spans
  breaks with `missing_parent`.
* **`inferred` covers several doubts** (unknown status, an ok span in between, a handled error); the `basis` says
  which, the label does not.
* `usually` is a fixed rule (≥ 5 examined, > half). No time window on the counts other than retention.
* The causal summary in the bundle covers the primary sample only; the issue endpoint covers up to 5 occurrences.
* No CLI command, no dashboard screen.

## Addendum 1 (2026-11-13) — two limits closed at their source

Code: `packages/sdk-core/src/request-link.ts`, the network collectors of `sdk-browser` and `sdk-react-native`,
`packages/sdk-node/src/bullmq.ts`, both scrubbers, `causal/rules.rs` (`opaque_execution_id`, `trace_propagated`).
Proof: `packages/sdk-browser/test/request-link.test.ts`, `packages/sdk-react-native/test/request-link.test.ts`,
`packages/sdk-node/test/identifiers.test.ts`, the scrubber tests on both sides, `crates/e2e/tests/causal.rs`
(`an_error_the_sdk_stamped_with_its_request…`, the opaque-id part of the job test), and the real Chrome run
(`scripts/p1-real-e2e.sh`), whose checker asserts the chain below edge by edge.

### A. An error and the request it came from

**Resolved.** The browser and React Native SDKs stamp an error with the `trace_id` + `span_id` of the request it
came from. No rule was added and none changed: the error is `part_of` the request by `span_id`, the request
`triggered` the handling by `trace_parent`, and the failure travels up by `span_parentage` — all proven, as they
already were when an application passed the ids by hand.

*What counts as proof.* Object identity, and nothing else:

| The error… | …names the request because |
|---|---|
| is what the instrumented `fetch` rejected with | the runtime created that object for that one call |
| has the rejection, or the `Response` / XHR, in its `cause` chain | the application wrapped it |
| holds the `Response` / XHR: `response`, `request` (axios), `meta.response` (tRPC's `TRPCClientError`) | the library built the error from that response; one batch response, several procedure errors, one request |
| was passed with it: `linkErrorToResponse(err, res)`, `captureException(err, { response: res })` | the application said so |

The association is a WeakMap entry keyed by the object, shared between bundles like capture marks — not a property on
the error: it works on frozen objects, application code cannot copy it onto another error by spreading or cloning,
and it ends with the object.

*What is deliberately not linked.*

* **Anything by time or order.** An error thrown in the same tick as a failed request, even with the request's own
  failure message, carries no ids; the two stay `preceded`. There is no "last failed request".
* **A copy.** `response.clone()`, or an error built from the parsed body that keeps no reference to the response.
* **An object two requests share.** The reason of one `AbortSignal` is the rejection of every fetch that used it: a
  second claim on an object withdraws the first for good (an XHR opened again is the one exception: it means its
  latest request).
* **A cancelled request** (`AbortError`): the application's decision, not a failure of the request.
* **Ids the caller passed** win over the stamp; the ambient span does not (the request is the more exact place).

*Every request is a span.* For the stamp to name something, a request has ids whether or not `traceparent` was sent;
`attributes.trace_propagated: false` says they never left the runtime. The engine then reports such a failed request
as `request_not_propagated` instead of `no_backend_handling` — the error ↔ request link is proven, and the chain ends
with the true reason. Cost: one `events_trace` index entry per request to a host that is not a propagation target,
where there was none before.

*A side effect that had to be fixed with it.* The collectors observed a fetch through a handler of their own on the
caller's promise. That marks the promise handled: the failure of a fetch nobody awaited never reached
`unhandledrejection` — the very error this addendum is about. The wrapper now returns a promise that settles exactly
as the original after the observation ran.

### B. Job identity that cannot be scrubbed away

**Resolved for current SDKs.** `execution_id` is `ex1` + 32 letters `a`–`p`: a hash of queue namespace, job id and
creation time (wire-v1 §3, §10.1).

*Why a new id format and not a scrubber exemption.* Both were considered.

* Exempting `execution_id` / `job_id` by key would not have been positional: the BullMQ attributes ride on **every**
  event emitted while a processor runs, so the rule would have been "a key with this name, anywhere" — exactly the
  pattern on application-chosen names a privacy rule must not be. And the old id embedded the job id, which an
  application chooses: a phone number or an e-mail address as a de-duplication id is common, and must stay scrubbed.
* A base-36 timestamp next to the job id would have survived, but would still have embedded the job id; with the job
  id redacted, two jobs created in the same millisecond (`addBulk`) would share an identity.
* So the id carries nothing readable and is the whole identity by itself; letters only cannot match a digit rule
  whatever is added later. `job_id` and `queue_namespace` stay free text, are still redacted when they look like
  personal data, and cost a label when they are — not the identity.

*Where an exemption is right.* A closed, positional list in both scrubbers (wire-v1 §10) for values the protocol
itself defines as identifiers and validates by grammar: `monitor` and `check_in_id` on `health` /
`argus.monitor.checkin` (a run id that is a millisecond timestamp was rewritten to `[card]`, the check-in rejected,
the run reported as missed), and the version / build fields of `app` in the server. The audit of every other
generated identifier is the table in wire-v1 §10.1; `job_id` is in it as deliberately scrubbed.

*Back-compat.* The server links attempts by a `<job id>@<timestamp>` id of published SDKs before 0.6.0-rc.2
(`@getargus/node` up to 0.3.0) and of `main` before `c2b0de6` whenever it arrives
intact (e2e). (Corrected 2026-11-14: this addendum said "SDKs up to 0.5.0". 0.5.0 was cut on 2026-11-13 with the
opaque id already in it and was never published; the opaque id was first published in the release candidate
0.6.0-rc.2 (npm `next`), and 0.6.0 never became a final version, nor did 0.7.0 (published only as `0.7.0-rc.1`):
the first final release with it, and the first after `@getargus/node` 0.3.0, is 0.8.0.) `job_identity_redacted` stays, for stored data and for SDKs that were not upgraded; it cannot occur for
an opaque id.

### Still open after this addendum

* The un-linked cases above stay correlation; an application that builds errors from parsed bodies needs the
  explicit call.
* React Native was exercised with a fetch-on-XHR fake and the real `@trpc/client`, not on a device or on Hermes.
* An execution that is in flight while the SDK is upgraded shows as two executions (old id, new id).
* The other limits listed above (late telemetry, retention, sampled-out spans, `inferred`) are unchanged.

## Dashboard follow-ups (D section)

Issue and event pages: the cluster as a directed graph (root candidates on top, consequences below), edges styled by
strength with `correlation_only` visibly different and never in the main chain, gaps as explicit "chain breaks here"
markers, `origin` as a breadcrumb (request → handling → job attempt n), clock skew shown on the hop instead of
reordering by time. Issue list: a "consequence of #B (7 of 8)" badge from `issue_links`, and a grouped view that folds
consequence issues under their cause.

## Addendum 2 (2026-11-14) — late evidence

The limit "links are stored from what had arrived when the later error was examined" is narrowed: a span or request
of the trace processed after an occurrence's examination queues it again — at most 3 times, one pending job, 20
occurrences per event, idempotent (ADR 0029 §4, `evidence_limits.rs`). Late request-id or digest matches are still
not followed. Clocks days apart were tested to change no edge (ADR 0029 §5).
