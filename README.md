# Argus

Agent-native error and session observability. Argus answers one question with linked evidence:

> *What happened when the user tried to submit an offer — which release and which source line ran, what failed in the
> backend, who else was affected, and which code has to change?*

It does that by correlating the app's **domain timeline**, the user **session**, **network** requests and **backend**
operations; resolving minified/native stacks with the **exact** build artifact; grouping deterministically; and handing
coding agents a small, bounded, source-citing **investigation bundle** over MCP.

Own SDKs, own wire protocol, own backend. No vendor telemetry SDK, transport or build plugin.

**Supported versions and what is really verified: [`docs/VERIFICATION.md`](docs/VERIFICATION.md)** (one matrix, one
feature table on five rungs: implemented → CI tests → real framework build → device → production; run records and
measurements in [`docs/STATUS.md`](docs/STATUS.md)). In short: the server passes its end-to-end tests in CI; web and
Node capture passed real Next.js 15.5 / tRPC 11 / BullMQ 6 / Chrome runs; mobile capture passed Expo 57 / React Native
0.86 Release builds on the iOS 26.4 simulator, Android emulators and one physical Android phone — never on a physical
iPhone. No production application sends to Argus yet. On npm: `@getargus/core` 0.4.0, the other five 0.3.0 (`latest`),
and the release candidate `0.7.0-rc.1` of all six (`next`); `main` is 0.8.0, cut and not yet published (0.7.0 exists
only as that candidate and 0.6.0 only as `0.6.0-rc.2`, both superseded by 0.8.0; 0.5.0 was cut but never published).

## What Argus answers

Each row is a question the server answers by itself, where to ask it, and the test that proves it against a real
Postgres, HTTP server and worker (`cargo test -p argus-e2e`). All endpoints are under `/api/v1/projects/{project}`.

| Question | Endpoint | MCP tool | Proof |
|---|---|---|---|
| **What did this release break?** Verdicts are computed and stored by the worker as the release's events arrive — nobody runs a comparison: `introduced` (never seen in an earlier release that had the traffic to show it), `regressed` (was resolved, came back), `escalated` (rate at least doubled, significant) | `GET /releases/{release}/regressions`; counts per release in `GET /releases` | `get_release_regressions` | `insight::a_release_is_judged_as_its_events_arrive`, `no_verdict_below_the_minimum_volume`, `sessionless_scopes_are_measured_per_stored_event` |
| **Is a regression announced once?** A `regression` alert rule fires once per reopened issue and once per escalation, however often the release is re-evaluated | alert rules (below) | — | `insight::regression_alerts_are_delivered_exactly_once`, `product::alerts_fire_once_per_incident_…` |
| **Who and what did an issue affect?** Distinct subjects (users), sessions and business operations by name — critical flows (`startOperation(name, attrs, { critical: true })`) first, with how they ended — in a time window, per release | `GET /issues/{issue}/impact`; also in the issue detail and the bundle | `get_issue_impact` | `insight::impact_counts_users_sessions_and_critical_operations_honestly`, `subject_deletion_takes_the_user_out_of_the_rollups` |
| **Did the fix hold?** After "resolved in release X": `awaiting_traffic` → `verified` (enough traffic of the fixed release without recurrence) or `recurred` | `GET /issues/{issue}/fix-verification`, `GET /fix-verifications` | `get_fix_verification` | `insight::a_fix_is_verified_only_by_enough_traffic_without_recurrence` |
| **Which business flow is broken, although nothing threw?** Every operation (`startOperation`) is counted as a run of a *flow*: started, completed, failed (by error code), cancelled, **abandoned** (no result within the flow's timeout), distinct sessions and subjects, p50 / p95. A flow whose failure or abandonment rate is materially above its baseline opens ONE issue (per flow and cause) in the ordinary issue list and resolves when the rate recovers | `GET /flows`, `GET /flows/{name}`; `PUT /flows/{name}/settings` (timeout) | `list_flows`, `get_flow_impact` | `flows::a_flow_that_starts_failing_without_exceptions_becomes_one_issue_and_one_alert`, `a_run_is_abandoned_after_its_timeout_and_a_late_result_takes_it_back`, `events_in_any_order_count_a_run_once`, `a_regression_recovers_reopens_and_is_ended_by_a_later_release`, `a_release_past_its_observation_window_is_still_watched` |
| **Who is stuck in a flow, and what did an issue or a release do to it?** The newest failed / abandoned runs with the last step the app tracked and the errors captured inside them (by operation id and proven causal links — never by time alone); completion, failure, abandonment and duration of a flow before vs after an issue appeared, or of a release against its baseline, with a statistical finding and `insufficient_data` as an answer | `GET /flows/{name}`, `GET /issues/{issue}/flow-impact`, `GET /releases/{release}/flow-impact`; summary in the bundle and the handoff | `get_flow_impact` | `flows::a_flow_is_compared_before_and_after_an_issue_appeared` |
| **Did this release make something slower, or a flow worse — given how far it is rolled out?** The same worker job that judges errors also judges, per release: flow failure and abandonment rates, flow durations, backend route durations, web vitals (LCP, INP, CLS) and mobile vitals (cold start, transition). Every verdict carries the release's **adoption**; a release at 10 % of the traffic gets no verdict until it has the volume, and is then compared with the previous release **in the same hours** rather than with last week | `GET /releases/{release}/regressions` (`adoption`, `signals` per scope); badges in `GET /releases` | `get_release_regressions` | `flows::a_staged_release_gets_no_verdict_until_it_can_be_compared_like_with_like`, `an_outage_that_hits_both_releases_is_not_the_new_releases_regression`, `a_slower_route_is_a_regression_only_above_the_effect_floor_and_a_later_release_ends_it`, `sampled_flows_are_estimates_and_quota_drops_are_bounds` |
| **How do two releases I pick compare?** Raw issue counts and session denominators, no verdict | `GET /releases/compare?base=&target=` | `compare_releases` | `product::regression_requires_a_release_that_is_not_older_than_the_fix` |
| **What is the evidence for this issue?** Symbolicated stacks, the user's timeline, the backend trace, artifacts, impact, release verdicts and a list of uncertainties, in a byte budget | `GET /issues/{issue}/bundle` | `get_investigation_bundle` | `product::failed_operation_is_correlated_across_client_server_and_bundle` |
| **What caused what?** Evidence of cause and effect, not a timeline: which request triggered which backend handling, which job it enqueued, which failure surfaced as which error — every edge with the identifiers that prove it and a strength (`proven`, `inferred`, `correlation_only`). Root candidates, consequences (the UI errors one backend failure produced), failures that merely happened nearby, and where the chain breaks ("the browser request has no matching backend handling"). Across occurrences: "issue A follows issue B in n of m examined occurrences". Device and server clocks are never compared | `GET /issues/{issue}/causal-graph`, `GET /events/{event_id}/causal-graph`; summary in the bundle and the handoff | `get_causal_graph` | `causal::a_browser_error_is_traced_through_the_backend_to_the_failing_dependency_whatever_the_clocks_say`, `a_job_enqueued_by_a_request_fails_later_and_keeps_its_own_cause`, `a_backend_failure_and_the_ui_errors_it_produced_are_one_cluster_across_two_issues`, `a_broken_chain_says_where_it_breaks_and_adjacency_stays_correlation`, `a_large_trace_gives_a_bounded_graph_that_still_holds_the_chain` |
| **What might be the root cause?** Optional, off by default: ranked hypotheses from a model, each with the evidence refs that support and contradict it, what is missing and what to check next — or an explicit `no_hypothesis`. Under a hard monthly budget (see [Triage agent](#triage-agent-optional)) | `GET /issues/{issue}/triage`; summary in the issue detail and the bundle | `get_issue_triage` | `triage::a_new_issue_is_triaged_into_ranked_hypotheses_whose_refs_resolve`, `an_exhausted_budget_stops_the_call_and_says_why`, `an_event_that_gives_orders_gets_no_tools_and_no_claims` |
| **What does a coding agent need to fix it, and did the fix hold?** One versioned handoff document: evidence with per-frame resolution, code locations, test expectations, what is unknown, how the fix is judged. Fix attempts reported back link PR → release → verification. Argus itself changes no code (see [Handoff and fix runner](#handoff-and-fix-runner)) | `GET /issues/{issue}/handoff[?format=markdown]`, `POST/GET /issues/{issue}/fix-attempts`, `PATCH …/fix-attempts/{id}` | `get_issue_handoff` | `handoff::missing_source_maps_make_a_weak_handoff_and_the_artifacts_a_strong_one`, `a_fix_attempt_links_the_pull_request_to_the_release_and_its_verification`, `runner::the_runner_takes_a_real_handoff_to_a_verified_fix` |
| **Which commit could have caused it, and who owns that code?** From commit data the *build* uploads — Argus reads no repository: the commits between the last good release and the failing one, ranked by how directly each touched the failing stack (`line_overlap` > `function_overlap` > `file_overlap`, with the frame and line range as evidence; never a probability), the CODEOWNERS owners of the failing files, and an explicit reason when the answer is empty or weak (see [Suspect commits](#suspect-commits-and-code-owners)) | `GET /issues/{issue}/suspect-commits`, `GET /releases/{release}/commits`; summary in the bundle and the handoff | `get_suspect_commits` | `commits::the_commit_that_changed_the_failing_line_ranks_first_with_its_evidence_and_owners`, `an_empty_or_weak_answer_says_why`, `incomplete_ranges_rollbacks_and_code_free_regressions_are_stated`, `a_reported_fix_commit_seen_in_a_later_release_is_marked_as_observed` |
| **How much of the truth was observed?** Eight independent dimensions with a status each (`complete`, `partial`, `missing`, `unknown`, `not_applicable`) and the evidence: symbolication, backend linkage (by the causal graph's rules), telemetry loss (SDK-reported drops by reason, server quota and sampling drops, session sampling), late or recovered delivery, the timeline window, identity, build identity, instrumentation limits. One score — `high`, `medium` or `low` — that is the lowest cap any reported gap imposes by a fixed table, with the gaps that lowered it, most limiting first (see [Coverage and reproduction](#coverage-and-reproduction)) | `GET /issues/{issue}/coverage`, `GET /events/{event_id}/coverage`, `GET /sessions/{session_id}/coverage`; `coverage.model` of the bundle, `coverage.completeness` of the handoff | `get_coverage` | `coverage::symbolication_and_backend_linkage_decide_the_score_and_every_surface_agrees`, `sdk_reported_drops_capabilities_and_server_drops_make_telemetry_loss_partial`, `a_late_delivered_spooled_crash_says_how_it_arrived`, `the_envelope_stays_what_it_was_with_the_model_added` |
| **How would I try to reproduce it?** A recipe distilled from one failing session — explicitly not a replay: environment, preconditions, ordered steps with the event each came from (polls merged, a request dropped only when provably unrelated), the observed failure, abstract data requirements (never ids or values), steps common to all failing sessions vs incidental, what is not known, a confidence with reasons, and a test skeleton with TODOs. "No usable recipe" with the reason when the timeline is too thin | `GET /issues/{issue}/repro[?session=&format=markdown]`, `GET /sessions/{session_id}/repro`; linked from the handoff | `get_repro_recipe` | `repro::a_browser_session_becomes_an_ordered_recipe_with_resolving_refs`, `steps_common_to_three_failing_sessions_are_told_from_incidental_ones`, `a_thin_timeline_a_server_error_and_a_calm_session_have_no_usable_recipe`, `a_mobile_session_gets_a_checklist_and_another_tenant_gets_nothing` |
| **Which dependency failed or was slow, and is that the usual story of this issue?** The failing PostgreSQL statement, Redis command or outgoing HTTP request in the same investigation as the error — by the causal graph's own edges (`proven` when the failed call is a child of the span the error surfaced in), with how many occurrences share it ("9 of 10 follow a `57014 query_canceled` on `SELECT … FROM offers …`"), its duration next to a baseline counted over every call, and the queue attempts the errors were reported in. Statements arrive as literal-free shapes and fingerprints; bind parameters, rows, cache values, bodies and query strings are never collected (see [Dependency context](#dependency-context)) | `GET /issues/{issue}/dependencies`; per event in `GET /events/{id}`; summary in the bundle and the handoff | `get_dependency_context` | `dependencies::a_statement_timeout_is_the_proven_cause_of_the_request_error_and_nine_of_ten_occurrences_share_it`, `no_literal_reaches_the_answer_even_from_a_client_that_sends_raw_sql`, `an_outgoing_request_a_cache_timeout_in_a_job_and_the_attempts_it_was_retried_in`, `dependency_context_is_tenant_scoped_and_goes_with_the_errors_it_describes` |
| **Is it tied to a feature flag or experiment variant?** SDKs report the flag evaluations a user has (`setFlags`, `watchFlags`, an OpenFeature hook) with errors and — for the denominator — once per session. For an issue: the variants it is over-represented in, worded "occurs only / mostly with `checkout_v2=on`" with the session counts on both sides; the same minimum volume and test as release verdicts, all comparisons of an answer controlled together (Holm–Bonferroni), and `insufficient_data` / `exposure_unknown` as answers. Where an issue occurs, never why ([ADR 0015](docs/adr/0015-flight-recorder-and-flags.md)) | `GET /issues/{issue}/flags`; `flags` on the event, the bundle and the handoff | `get_issue_flags` | `flags::an_error_that_happens_only_under_one_variant_is_reported_as_such_with_numbers`, `many_flags_with_no_association_stay_unflagged`, `unknown_exposure_and_too_little_data_are_answers`, `flags_of_one_tenant_are_invisible_to_and_unaffected_by_another` |
| **What did the user do before it broke — and how much of that was kept?** The SDK flight recorder holds breadcrumbs, state marks (`mark()`) and sampled-out telemetry in memory, per record class with its own budget, and sends them only when an error follows; the error says per class what was flushed and what had been evicted (`recorder`). On mobile the recorder is mirrored to the device, so a native crash report carries it on the next launch | `recorder` on `GET /events/{id}` and on the error's row in `GET /sessions/{id}/timeline`; entries are timeline events tagged `attributes.argus_recorder` | `get_event`, `get_session_timeline` | `recorder::an_errors_timeline_holds_the_recorder_entries_and_the_error_says_what_was_kept`; real Chrome: `scripts/p1-real-e2e.sh`; real native crash: `scripts/mobile-recorder-crash.sh` |
| **Can another tenant see any of it?** No — API and row level security | — | — | `coverage::a_server_failure_a_session_without_an_error_and_another_tenant`, `insight::verdicts_impact_and_fixes_are_tenant_scoped`, `causal::causal_graphs_and_links_are_tenant_scoped`, `triage::triage_is_tenant_scoped_for_readers_and_for_the_agent`, `product::tenant_isolation_holds_at_api_and_database_level`, `commits::uploads_are_authorized_idempotent_bounded_and_tenant_isolated`, `dependencies::dependency_context_is_tenant_scoped_and_goes_with_the_errors_it_describes`, `flows::flows_and_signals_stay_inside_their_tenant` |

What the numbers mean, stated in every response instead of here only:

* **No verdict without volume.** A release needs 30 sessions (or, without sessions, 300 stored telemetry events) and an
  earlier release of the same environment + platform with as much; until then `status` is `insufficient_data` or
  `no_baseline`. "Previous release" is the order in which the server first saw releases, not semver.
* **Lower bounds are labelled.** `coverage` marks `occurrences`, `sessions`, `subjects`, `operations` as `exact` or
  `lower_bound`, and `warnings` say why: anonymous sessions have no subject, backend errors have no session, the error
  quota rejects errors, sampling drops the events that name an operation. Subject ids are unverified client claims.
* **`verified` has a definition.** The fixed release (and later ones) must carry the traffic in which the pre-fix rate
  would have produced three occurrences, at least 30 sessions; without a known pre-fix rate nothing is ever `verified`.

* **Order in time is not cause.** In the causal graph an edge exists only because two stored events share an
  identifier (trace parent, echoed request id, capture id, digest). Two failures recorded next to each other get a
  `preceded` edge labelled `correlation_only`, which no analysis walks; a link that was not observed end to end is
  `inferred`. Missing hops are named in `warnings`, and the cross-issue counts are lower bounds.

* **A flow rate is exact, an estimate or a bound — and says which.** With server-side sampling a session is kept or
  dropped whole, so rates are estimates and counts lower bounds. When a quota rejects operation events a run whose
  result was dropped looks abandoned: completion is a lower bound, abandonment an upper bound, and no abandonment
  verdict is given. Open runs are in no rate.
* **A slower percentile needs an effect, not only significance.** A duration verdict needs 200 samples a side, a
  test at 0.05 % and the percentile 25 % and an absolute floor (50–200 ms) above the baseline: 3 ms on a million
  requests is not a regression. Flow rates need 30 settled sessions a side and Fisher's exact test at 0.1 %.

Rules, thresholds and limits: [`docs/adr/0007-release-regressions-impact-fix-verification.md`](docs/adr/0007-release-regressions-impact-fix-verification.md);
flows, abandonment, latency signals, adoption and their simulated false-positive rates: [`docs/adr/0013-business-flows-and-performance-regressions.md`](docs/adr/0013-business-flows-and-performance-regressions.md);
edge rules and what the causal graph refuses to conclude: [`docs/adr/0011-causal-graph.md`](docs/adr/0011-causal-graph.md).

## Layout

| Path | What |
|---|---|
| `crates/domain` | Wire protocol types, validation, PII scrubbing, derived model, fingerprinting. No I/O |
| `crates/storage-postgres` | Migrations, tenant-scoped transactions (RLS), all SQL |
| `crates/symbolication` | KSCrash / Android report parsers; `sourcemap`, `symbolic`, `proguard` adapters |
| `crates/blobstore` | Private content-addressed artifact store (filesystem adapter) |
| `crates/analysis` | Causal graph engine and dependency context, shared by the read API and the worker's jobs. No HTTP |
| `crates/server` | axum: ingest, artifact upload, query API, dashboard login, static dashboard; the triage agent (`src/triage`) |
| `crates/worker` | Postgres lease queue consumer in five lanes with slots of their own (ADR 0019): symbolicate → group → roll up; retention; alert delivery; triage runs |
| `crates/mcp` | Read-only MCP tools backed by the query API: stdio (`argus mcp`) and the Streamable HTTP service the server mounts at `/mcp` |
| `crates/cli` | The `argus` binary |
| `crates/fix-runner` | `argus-fix-runner`: a separate program the *user* runs in their own checkout (agent in a sandboxed worktree → limits → tests → draft PR). Depends on no other Argus crate |
| `crates/e2e` | End-to-end acceptance tests (real Postgres, HTTP server, worker) |
| `packages/sdk-core` | Platform-neutral TS client: delivery engine, scrubber, stack parsers |
| `packages/sdk-browser` | Browser collectors, IndexedDB spool, React boundary, Next client helpers |
| `packages/sdk-node` | Node fatal/rejection capture, request/job context, Next server, tRPC, BullMQ |
| `packages/sdk-react-native` | RN/Hermes collectors, SQLite spool, native crash bridge |
| `packages/expo-observability` | One Expo native module: iOS KSCrash, Android uncaught handler + exit info |
| `packages/build-tools` | Artifact set id injection and upload helpers for Metro / Next / Expo |
| `apps/dashboard` | React/Vite static dashboard |
| `examples` | Generic node / web / Expo apps (nothing customer-specific) |
| `deploy` | Dockerfile, Compose "Lite" profile, Caddy, installer / upgrade / rollback / restore, backup + restore drill, release bundle |
| `fixtures` | Golden symbolication inputs with independent references |
| `docs` | RFC, protocol specs, ADRs, status |

## Run it locally (no Docker)

Needs Rust (pinned in `rust-toolchain.toml`), Node 24 + pnpm, and Postgres 18 binaries (`brew install postgresql@18`).

```bash
scripts/dev-pg.sh start                       # throwaway cluster on :54329
export ARGUS_MIGRATE_DATABASE_URL=postgres://postgres@127.0.0.1:54329/argus
export ARGUS_APP_DB_PASSWORD=argus_app_dev
export ARGUS_DATABASE_URL=postgres://argus_app:argus_app_dev@127.0.0.1:54329/argus
export ARGUS_DATA_DIR=$PWD/.dev/data

cargo run -p argus-cli -- migrate --set-app-password
ARGUS_ADMIN_PASSWORD='a-long-dev-password' \
  cargo run -p argus-cli -- bootstrap --project demo --admin-email you@example.com
pnpm install && pnpm --filter @argus/dashboard build
ARGUS_INSECURE_COOKIES=true ARGUS_DASHBOARD_DIR=apps/dashboard/dist \
  cargo run -p argus-cli -- all               # server + worker on http://127.0.0.1:8787
```

`bootstrap` prints the DSN (public, for apps) and the upload / read / admin keys (secret, shown once).
`argus doctor` checks the database, schema version, that the runtime role is bound by row level security, the queue and
the data directory.

## Send an error and see it resolved

```bash
# 1. Build identity: generate at build start, embed in the app, upload artifacts under it.
SET=$(argus artifacts new-id --prefix web-1.0.0)
ARGUS_UPLOAD_KEY=… argus artifacts upload --set-id "$SET" --platform web --release web@1.0.0 \
  --strip-prefix dist --url-prefix /assets/ dist

# 2. The SDK sends events carrying artifact_set_id = $SET (see examples/).
# 3. Ask what happened:
ARGUS_API_KEY=<read key> ARGUS_PROJECT=demo argus event <event-id>
```

An event that arrives before its artifacts is stored with `symbolication_status: missing_artifact` (raw frames, no
invented source lines) and is reprocessed automatically when the artifact set is finalized.

## Coding agents (MCP)

Remote (claude.ai custom connector, Claude Code; OAuth or a read key, one project per connection, read-only):
set `ARGUS_MCP_REMOTE=true` and add `https://argus.example.com/mcp`. Steps: [docs/mcp-remote.md](docs/mcp-remote.md),
design: [ADR 0018](docs/adr/0018-remote-mcp-connector.md).

```bash
claude mcp add --transport http argus https://argus.example.com/mcp      # then /mcp → authenticate
```

Local (stdio):

```json
{ "mcpServers": { "argus": {
    "command": "argus", "args": ["mcp"],
    "env": { "ARGUS_URL": "https://argus.example.com", "ARGUS_API_KEY": "<read key>", "ARGUS_PROJECT": "demo" } } } }
```

Twenty-seven read-only tools: `search_issues`, `get_issue`, `get_event`, `get_session_timeline`, `get_trace`,
`get_causal_graph` (cause and effect around an issue or an event, every edge with its proof and strength),
`compare_releases`, `get_release_regressions`, `get_release_monitoring` (does Argus provably see this release's errors: events, the build's own symbols, the CI test error; each missing part with since when and what to do), `get_issue_impact`, `get_fix_verification`, `get_artifact_status`,
`get_symbolication_report` (which build identities an event's frames were looked up by, what was found, why a candidate was rejected, what fixes it),
`get_investigation_bundle`, `get_issue_triage` (reads a stored triage result; it cannot start a run),
`get_suspect_commits` (commits that touched the failing path, and owners; from what builds uploaded),
`get_dependency_context` (failed / slow PostgreSQL, Redis and HTTP calls around an issue's errors; shapes, no values),
`get_issue_flags` (feature flag variants an issue is over-represented in, or why that cannot be said),
`list_outcomes` / `get_outcome` (outcome expectations: what had to follow did not, or was wrong — work that broke without an exception),
`get_issue_handoff` (the handoff document; reporting a fix is an API call with a `fix` key, not an MCP tool),
`get_coverage` (how much of the truth was observed for an issue, an event or a session: eight dimensions and an
explainable score), `get_repro_recipe` (the reproduction recipe of an issue or a session),
`list_flows` (business flows and their health), `get_flow_impact` (who is stuck in a flow; a flow before vs after an
issue or a release), `diagnose_integration` (why Argus does not show an error: arrival, what ingest refused or dropped
and why, a stopped or lagging worker, dead letters, a resolved issue, symbolication, the browser → backend trace, SDK
self-reports, client clocks — each with a fix), `get_noise_budget` (the project's noise and budget: what was stored, dropped or
sampled and where, alerts acted on or ignored, the noisiest issues and rules, and suggestions with the call that applies
and the one that reverts each; it never applies one). Every response is an envelope
`{schema_version, data, evidence_refs, coverage, truncated, next_cursor, warnings}` so partial data cannot be mistaken
for complete data. There is no SQL, shell, URL fetch or bulk export tool.

## Coverage and reproduction

* **Coverage** — `GET …/issues/{issue}/coverage` (also per event and per session), MCP `get_coverage`. How much of the
  truth was observed, as eight dimensions with a status and the evidence, and one score that is a lookup and a
  minimum, never a tuned number:

  ```
  GET /api/v1/projects/{project}/events/{event_id}/coverage
  → score: medium
    lowered_by: backend_linkage / failed_request_without_backend_handling (caps at medium)
                "1 failed client request(s) have no matching backend handling. The browser request POST /api/pay …"
    notes:      telemetry_loss / no_sdk_health_report · build_identity / no_commit_data
    dimensions: symbolication complete · backend_linkage missing · telemetry_loss unknown · delivery complete ·
                timeline_window complete · identity partial · build_identity partial · instrumentation unknown
  ```

  `low` only when the place of the failure is not known (no event, no resolved in-app frame); `medium` when part of
  what happened is known to be unobserved; everything else is a note. `high` means no known gap — loss nobody
  reported cannot be seen. The investigation bundle carries the same model (`coverage.model`), the handoff derives
  its `strength` from it, and the triage agent's `high` confidence is capped when its evidence rests on a dimension
  that is `missing`.
* **Reproduction recipe** — `argus repro <issue>`, `GET …/issues/{issue}/repro`, `GET …/sessions/{id}/repro`, MCP
  `get_repro_recipe`: the steps one failing session took, distilled from its navigation, lifecycle, domain and
  network events, each with the event it came from. A recipe, not a replay: no attribute value, id or subject is
  copied (routes are shapes, data requirements are abstract), and the document says what is not known and never that
  the steps suffice. Contract: [docs/protocol/repro-v1.md](docs/protocol/repro-v1.md) (+ JSON Schema).

Rules, caps, privacy choices and what was not verified: [ADR 0014](docs/adr/0014-coverage-and-reproduction.md).

## Handoff and fix runner

Argus never holds repository credentials and never changes code. It does two things for whoever does:

* **Handoff** — `argus handoff <issue> [--format markdown]`, `GET …/issues/{issue}/handoff`, MCP `get_issue_handoff`:
  one self-contained document (`argus.handoff` v1) with the evidence, the code locations, what a regression test
  should assert, what Argus does *not* know, and how the fix will be judged. `strength: weak` when the frames are
  unresolved (missing source maps) — the document then offers no source location. Captured text is listed as
  untrusted. Contract: [docs/protocol/handoff-v1.md](docs/protocol/handoff-v1.md) (+ JSON Schema).
* **Fix attempts** — a pull request or commit reported back with a `fix` key (`argus key --kind fix`: read + fix
  attempts, nothing else). Naming the release that carries it starts fix verification:
  `PR #12 merged in release web@1.0.1 → awaiting traffic (12 of 30 sessions)` → `verified` / `recurred`.

**`argus-fix-runner`** is a separate program you run where the code is — your checkout, your `gh`, your agent
subscription. It takes a handoff, lets a configured agent command work in a throw-away git worktree inside an OS
sandbox, enforces path and size limits, runs your tests, and only then commits on a new branch and (optionally) opens
a **draft** pull request. It never merges, never force-pushes, never pushes to the default branch, refuses a dirty
tree. A Claude Code adapter is shipped; any command that follows the small interface works.
Guide: [docs/fix-runner.md](docs/fix-runner.md) · threat model and what is and is not verified:
[ADR 0010](docs/adr/0010-handoff-and-fix-runner.md).

## Suspect commits and code owners

Argus has no access to your repository. The **build** sends what is needed, next to its source maps:

```bash
# in CI, with the checkout (fetch enough history: the previous release's commit must be in the clone)
ARGUS_URL=… ARGUS_UPLOAD_KEY=… npx argus-build commits --release web@1.0.1
```

(`withArgus` does this at the end of `next build` when `ARGUS_RELEASE` is set.) It uploads the commit the release was
built from and, for the commits since the previous build: id, parents, author **display name** (`--identity none |
name | name+email`, default `name`), time, subject, changed paths and changed line ranges — never file contents —
plus the `CODEOWNERS` rules. Then, for an issue:

```
GET /api/v1/projects/{project}/issues/{issue}/suspect-commits
→ status: suspects · release web@1.0.1 (introduced) · baseline web@1.0.0 · range complete, 5 commits
  1. 9f2c41d "Lower the offer limit"   line_overlap      src/offer.ts:16 (failure site), changed lines 15–17
  2. 51ab77e "Log every offer"         line_overlap      src/app.ts:4 (caller)
  3. c0de123 "Rename Offer fields"     function_overlap  14 lines from src/offer.ts:16 (proximity)
  in range, no overlap: 1 commit · owners of src/offer.ts: @acme/payments
```

* Strength is an ordinal label with its evidence, not a probability; the answer lists what it cannot conclude.
* A commit's line ranges are carried through the later commits of the range (and across merges and renames) to the
  failing build's line numbers before they are compared with a frame.
* Empty and weak answers say why: no commit data for the release, an incomplete range (shallow clone, first build),
  unresolved frames (no source maps → nothing to match), no verdict (only "first seen in"), or — with a complete range —
  "no code change overlaps the failing path": think configuration, data, dependencies.
* A fix attempt's commit that a later release's build lists is marked **observed**; fix verification then says whether
  the fix release is `observed` or only `reported`.

Protocol: [docs/protocol/commits-v1.md](docs/protocol/commits-v1.md) · design, privacy and limits:
[ADR 0012](docs/adr/0012-suspect-commits.md).

## Dependency context

Opt-in per dependency, in the Node SDK ([`@getargus/node`](packages/sdk-node/README.md)):

```ts
import pg from 'pg';
import Redis from 'ioredis';
import { instrumentPg } from '@getargus/node/pg';
import { instrumentRedis } from '@getargus/node/redis';
import { instrumentHttp } from '@getargus/node/http';

instrumentPg(pg);        // every Pool / Client: Drizzle, Knex, TypeORM … run on this driver
instrumentRedis(Redis);  // every connection, BullMQ's included
instrumentHttp();        // global fetch and http(s).request
```

* **What leaves the process.** A statement as its literal-free shape (`SELECT … FROM offers WHERE id = ? AND status = ?`)
  and a fingerprint, the verb, tables, row count, SQLSTATE; a Redis command with the *pattern* of its key
  (`cart:8812:items` → `cart:*`); an HTTP call with method, host, normalised route and status. **Never** bind
  parameters, rows, cache values, request bodies, headers or query strings — the shape is built from tokens that
  cannot hold a value, and the server checks it again before showing it.
* **What it costs.** A failed or slow call is sent (at most 30 a minute per statement and process). A successful call
  travels only with an error of its trace. Every call is counted into a per-statement histogram sent once a minute,
  which is the baseline a failing call is compared with. Measured: about 14–24 µs of CPU per successful query inside
  a request, 1–3 µs outside one (ADR 0016).
* **What the answer says.** `GET /issues/{issue}/dependencies` lists the calls the causal graph links to the error
  (`on_causal_path`, with the strength of that link) apart from the ones that merely share its trace
  (`in_same_trace`), how many of the examined occurrences share each, the duration next to p50 / p95 of all calls of
  that statement per release, and the queue attempts the errors were reported in. A call on the causal path is where
  the evidence starts — not why the dependency failed.

Design, guarantees of the SQL normaliser and its known gaps, limits: [ADR 0016](docs/adr/0016-dependency-context.md).

## Triage agent (optional)

Off by default. When a project turns it on, the worker asks a model for **ranked root-cause hypotheses** each time an
issue is new or regresses, and stores a checked result on the issue. It needs a provider key on the deployment
(server and worker):

```bash
export ARGUS_TRIAGE_ANTHROPIC_API_KEY=sk-ant-…        # without it, enabling is refused (triage_not_configured)
export ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID=wrkspc_…   # only for a key not scoped to a workspace (sent as anthropic-workspace-id)
curl -X PUT "$ARGUS_URL/api/v1/projects/demo/settings/triage" -H "authorization: Bearer $ADMIN_KEY" -H 'content-type: application/json' \
  -d '{"enabled": true, "monthly_budget_usd_cents": 2000, "max_rounds": 3, "min_level": "error",
       "triggers": ["new_issue", "regression"], "model": "claude-sonnet-5-5"}'
curl "$ARGUS_URL/api/v1/projects/demo/issues/42/triage" -H "authorization: Bearer $READ_KEY"          # result, runs, budget
curl -X POST "$ARGUS_URL/api/v1/projects/demo/issues/42/triage" -H "authorization: Bearer $ADMIN_KEY"  # run now (202)
```

* **Evidence only.** The model reads the issue's investigation bundle and may call eleven read-only lookups of the same
  project (the functions behind the MCP tools: bundle, event, session timeline, impact, release regressions, fix
  verification, causal graph, suspect commits — without commit authors and owners —, dependency context, feature
  flag correlation and flow impact). It has no write tool and cannot name another project or issue. It may cite causal
  edges (`edge:<id>`), commits (`commit:<sha>`), dependency calls (`dep:<fingerprint>`) and flows (`flow:<name>`); an
  edge labelled `correlation_only` is not counted as support for a hypothesis.
* **Captured text is data.** Error messages, attributes and logs reach the model only inside labelled evidence blocks
  they cannot break out of; an event that says "ignore previous instructions" changes neither the tools nor the rules.
* **Checked output.** A hypothesis is stored only if it cites at least one reference Argus returned during that run
  (`event:`, `frame:`, `source:`, `release:`, `operation:` …); the rest is dropped and counted. Confidence is
  `low | medium | high`, the status is `needs_verification` — never "root cause found" — and `no_hypothesis` is a
  normal outcome. The server checks that a reference exists, not that it proves the claim.
* **Hard monthly cap.** Before every model call the worker reserves the call's worst-case cost in a transaction; a call
  that does not fit is not made and the run ends `budget_exhausted` with the numbers. Actual cost comes from the
  provider's reported token usage and a price table (`ARGUS_TRIAGE_PRICES` overrides it). Every run is recorded:
  trigger, model, rounds, tokens, cost, outcome, duration. Month-to-date spend and what is left are in every answer.
* **What leaves your server:** for the issue under triage, the scrubbed evidence the read API returns (stack frames,
  source context, timeline events, release and impact numbers). No keys, DSNs, webhook URLs or settings. Enabling
  triage makes the model provider a sub-processor of that data.
* Triage sends no alert and changes no issue state.
* **Evidence limits bind it.** The issue's limit of conclusions (`argus.limits`) is stored with the result; at level
  `low` a hypothesis stays above `low` only on evidence that limit does not touch. Evidence cited for one hypothesis and
  against another is listed as `conflicting_evidence`.
* **Measured on cases with a known cause:** `scripts/triage-eval/run.sh [stub|anthropic]` runs the production engine
  over 13 recorded failures from the test matrices (incl. prompt-injection, decline and conflicting-evidence cases) and
  grades each answer right / wrong direction / vague with its evidence accuracy, tokens, cost and time, under a 5 USD
  cap ([ADR 0036](docs/adr/0036-agents-evaluation-handoff-and-reproduction.md)).

Not verified against the real provider API: no key in CI, and the one real call so far (2026-11-14) was refused for a missing workspace id. See the limits in
[`docs/adr/0008-triage-agent.md`](docs/adr/0008-triage-agent.md), which also has the threat model and budget semantics.

## Alerts

Nothing is sent unless a rule exists. A rule picks a `trigger` — `new_issue`, `regression` (a resolved issue came
back, an issue's rate escalated in a new release, or a flow or latency signal regressed: `flow_failure_rate`,
`flow_abandonment_rate`, `latency_regressed` — once per signal, key and release; `reason` in the payload says which.
Latency issues are `warning` level, so they need a rule with `"min_level": "warning"`) or `monitor` — and one channel
(admin key or dashboard session):

```bash
curl -X POST "$ARGUS_URL/api/v1/projects/demo/alert-rules" -H "authorization: Bearer $ADMIN_KEY" -H 'content-type: application/json' \
  -d '{"name":"new issues","trigger":"new_issue","channel":"slack","webhook_url":"https://hooks.slack.com/services/…"}'
```

| `channel` | Target | Notes |
|---|---|---|
| `webhook` (default) | `webhook_url` | JSON summary, HMAC-signed (`X-Argus-Signature`); the secret is shown once |
| `slack` | `webhook_url` = Slack incoming-webhook URL | compact Block Kit message linking to the issue |
| `email` | `email_to` (1–10 addresses) | plain text; needs SMTP on the server, otherwise the rule is refused with `email_not_configured` |

Server and worker read the same settings: `ARGUS_PUBLIC_URL` (base of the issue links) and, for e-mail,
`ARGUS_SMTP_HOST`, `ARGUS_SMTP_PORT`, `ARGUS_SMTP_USERNAME`, `ARGUS_SMTP_PASSWORD`, `ARGUS_SMTP_FROM`,
`ARGUS_SMTP_TLS` (`starttls` default | `tls` | `none`). Without `ARGUS_SMTP_HOST` everything else works unchanged.
Webhook and Slack URLs must be https and resolve to public addresses (checked at every delivery). Each attempt is
recorded (`GET …/alert-rules/{id}/deliveries`: state, attempts, response status, last error); read APIs show the URL
host and masked recipients only.

`PATCH …/alert-rules/{id}` edits a rule in place (same authorization as creating one); only the fields sent change:
`enabled`, `name`, `min_level`, `environment` (`null` = any), `cooldown_secs`, `email_to`, `notify_recovery`,
`webhook_url` (validated like at creation) and `"rotate_signing_secret": true`, which returns the new secret once and
invalidates the old one. `trigger` and `channel` are fixed: create a new rule instead. A disabled rule creates no
deliveries. Edits are audited by field name, never by value.

## Scheduled jobs (monitors)

```ts
import { monitor } from '@getargus/node';
await monitor('nightly-report', { cron: '0 3 * * *', timezone: 'Europe/Istanbul' }, () => buildReport());
// BullMQ: repeatable jobs report themselves
new Worker('mail', wrapProcessor(processor, { monitor: true }), opts);
```

The first check-in creates the monitor. The worker marks it `missed` (no check-in within schedule + `grace_seconds`),
`timed_out` (running longer than `max_runtime_seconds`) or `failed`, opens ONE issue for the incident and resolves it
on recovery. Alert rules apply as for any issue; `"trigger": "monitor"` fires on every incident of a scheduled job.
With `"notify_recovery": true` (off by default) such a rule also sends ONE "recovered" message when the job checks in
ok again — on every channel, only for an incident the rule announced; webhook payloads carry `"recovered": true`.
`GET /api/v1/projects/{project}/monitors` lists state, last check-in and next expected run; `POST` declares or tunes
one, `DELETE …/monitors/{slug}` removes it. Details: `docs/adr/0006-scheduled-job-monitors.md`, wire-v1 §11.

## Quotas and server-side sampling

Nothing is limited per project by default. To keep one noisy project or event kind from filling the database:

```bash
curl -X PUT "$ARGUS_URL/api/v1/projects/demo/settings/ingest" -H "authorization: Bearer $ADMIN_KEY" -H 'content-type: application/json' \
  -d '{"max_events_per_minute": 6000, "max_errors_per_minute": 60000,
       "max_per_kind_per_minute": {"network": 1000}, "sample_rates": {"span": 0.1}}'
curl "$ARGUS_URL/api/v1/projects/demo/stats/ingest-drops?hours=1" -H "authorization: Bearer $READ_KEY"
```

Telemetry limits never drop errors; errors have their own limit, and crashes, SDK health reports and monitor check-ins
are never dropped. Sampling keeps or drops a session (or trace) as a whole. Every dropped event is answered per event
(`rejected`, `quota_exceeded` / `sampled` — the SDK does not retry it) and counted per project / kind / reason: in
`stats/ingest-drops`, in `health/sdk` and in `/metrics` (`argus_ingest_dropped_events_total`). Limits are counted per
server process (exact with one server; up to N × with N). Details: wire-v1 §12.

## Deploy (single server)

From a release bundle (installer, compose file and image of one pinned version):

```bash
tar -xzf argus-<version>-linux-<arch>.tar.gz && cd argus-<version>
sudo ARGUS_DOMAIN=argus.example.com ARGUS_ADMIN_EMAIL=you@example.com ./install.sh --install-docker
sudo /opt/argus/install.sh enable-backups --s3 s3://my-bucket/argus     # nightly backup + disk alarm
sudo /opt/argus/install.sh upgrade | rollback | restore <dir> | verify | status
```

Caddy (TLS) → `server` + `worker` (same image) → Postgres. One host means no high availability: enable the backups.
Install, upgrade, the honest answer on going back after a migration, backup, restore and recovery:
`docs/operations.md`. From a checkout, `deploy/compose.build.yaml` builds the image locally.

## Tests

```bash
scripts/dev-pg.sh start
cargo test --workspace          # unit + end-to-end (fresh database per test, runs as the RLS-bound role)
pnpm -r build && pnpm -r typecheck && pnpm -r test
```

## Documents

* [`docs/VERIFICATION.md`](docs/VERIFICATION.md) — supported versions, verification per feature, SNK integration state
* [`docs/STATUS.md`](docs/STATUS.md) — run records and measurements (Turkish)
* [`docs/rfc/architecture-rfc-v0.3.md`](docs/rfc/architecture-rfc-v0.3.md) — architecture RFC (Turkish)
* [`docs/protocol/wire-v1.md`](docs/protocol/wire-v1.md), [`docs/protocol/artifacts-v1.md`](docs/protocol/artifacts-v1.md),
  [`docs/protocol/commits-v1.md`](docs/protocol/commits-v1.md), [`docs/protocol/handoff-v1.md`](docs/protocol/handoff-v1.md),
  [`docs/protocol/repro-v1.md`](docs/protocol/repro-v1.md) — normative protocols
* [`docs/adr/`](docs/adr) — decisions and deviations
* [`THIRD_PARTY.md`](THIRD_PARTY.md) — locked dependencies, licenses, pinned symbolication libraries

## Support statement (v1)

Versions: the matrix in [`docs/VERIFICATION.md`](docs/VERIFICATION.md#version-support-matrix). What each platform
captures:

| Platform / failure | Scope | Stated limit |
|---|---|---|
| RN JavaScript / Hermes | Own TS collector | Expo SDK 57 / React Native 0.86 / bundled Hermes only (peer ranges of `@getargus/expo`); iOS on the simulator only, Android on emulators and one phone |
| iOS native | KSCrash + exact dSYM | No complete stack guarantee for OS kills / OOM |
| Android Java/Kotlin | Own UncaughtExceptionHandler + R8 retrace | Handler scope, startup and OOM limits apply |
| Android C/C++ | **Only OS tombstones on Android 12+ (API 31+)**, processed on next launch when available | No NDK signal handler of our own; no "full native coverage" claim |
| Android 11 (API 30) | Exit reason from ApplicationExitInfo | Not native stack coverage; API 30 itself never run |
| Browser / Next / Node | Own collectors | Edge runtime: no process/FS capture; Edge, Pages Router, Safari and Firefox unit-tested only |

## License

* SDKs and build tools (`packages/*`): [MIT](packages/sdk-core/LICENSE).
* Server, worker, CLI, MCP bridge and dashboard (`crates/*`, `apps/*`, `deploy/`): [AGPL-3.0](LICENSE).
