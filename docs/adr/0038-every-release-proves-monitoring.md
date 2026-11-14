# ADR 0038 — Every release proves that monitoring works

Status: accepted · 2026-11-14 · Asked by the owner (a non-developer running a marketplace app, SNK): prevent "we
installed it but we were not getting the errors" · Builds on ADR 0020 (release / build identity, artifact sets),
ADR 0022 (the server's integration diagnosis), ADR 0030 (release health, the repeated-looks gate), ADR 0034 (flood
caps), ADR 0037 (issue priority) · Migration 0031 · Code: `crates/domain/src/canary.rs` (token format),
`crates/storage-postgres/src/monitoring.rs` (canaries, arrivals, canary issue, stored check, queue),
`crates/server/src/ingest.rs` (`recognize_canaries`), `crates/worker/src/process.rs` (canary grouping,
`evaluate_monitoring`), `crates/server/src/monitoring/check.rs` (the judgement, pure),
`crates/server/src/monitoring/mod.rs` (routes, `evaluate_project`, the alarm), `crates/server/src/artifact_resolve.rs`
(the artifact lookups the worker and `resolve-check` share), `crates/storage-postgres/src/alerts.rs`
(`fan_out_monitoring`), `crates/storage-postgres/src/ops.rs` (`argus alarms` / `GET …/alarms`),
`crates/mcp/src/lib.rs` (`get_release_monitoring`) · Tests: `crates/server/src/monitoring/check.rs` (unit),
`crates/domain/src/canary.rs` (unit), `crates/e2e/tests/release_monitoring.rs` (real ingest + worker + API + MCP +
alert delivery), `crates/e2e/tests/security_isolation.rs` (routes, tables, tool) · Protocol:
`docs/protocol/release-monitoring-v1.md`

## The problem

Argus could say why one error is missing (ADR 0022) when someone asked. Nobody asks after a deploy that "works". A
release whose build lost its DSN, whose symbols went to another build id, whose consent default switched everything
off, or whose CI never uploaded its source maps looked exactly like a release without errors: quiet. Quiet is the
outcome the owner cannot tell apart from success.

## Decision

Every release × app (platform, environment) has a **monitoring state** the worker keeps up to date —
`proven`, `partly`, `not_proven` or `no_traffic` — made of **parts**, each `proven`, `missing`, `not_applicable` or
`unknown`, each with the time it reached that status (`since`), a plain-language reason and a fix. **Nothing is
proven by default**: a part is proven only by evidence of this release, an `unknown` part is no proof, and `proven`
needs every applicable part proven. A CI step can add the strongest evidence there is: a **canary**, a test error the
app's real build throws, registered first, recognised on arrival.

### 1. Canary = a registered token

`POST …/canaries {release, platform?, environment?, ttl_seconds}` returns `argus-canary-<32 hex>` (a v4 UUID) and an
expiry (60 s … 1 h, default 15 min). The app's build throws an error whose message contains the token. Ingest treats an
error / crash event as a canary **only** when all hold: the message contains the prefix `argus-canary-` (a substring
search — events without it pay nothing else), the 32 hex digits after it hash (SHA-256) to a canary of **this
project**, it has not expired, the event names **the canary's release** (and its platform / environment when the
canary names one), and the canary has relabelled fewer than **10** events. A random string, a copied token in another
release, an expired token or the 11th copy is an ordinary error: it alerts, is triaged and counts like any other
(`a_canary_stays_out_of_…`). The server stores only the token's hash; the token travels in the event, which is
scrubbed like every event (32 hex digits are not touched by the scrubber's digit rules, as a trace id is not).

**Credential.** The read key, as the contract fixed. `argus-build verify` already holds it (it reads `…/diagnose`), and
the effect of a registration is bounded: it relabels at most 10 errors of one release that carry a server-generated
secret, for at most an hour, and at most 50 canaries per project are live at once (429 beyond). The upload key was the
alternative (CI holds it too); it was not taken because the query API never accepted it and the probe reads the
outcome with the read key anyway. Ingest keys are refused (403): an app must never be able to register one.

**Where a canary goes.** Stored like every error, symbolicated with the build's artifacts, grouped into the project's
**canary issue of its platform** (fingerprint `argus-canary:<platform>`, `issues.canary = true`, title "Argus test
error (canary) from web", level `info`) — visible in the issue list with `canary: true`. It never reaches: alert
fan-out (no `new_issue` / `regression` trigger), automatic triage, priority (`priority_dirty = false`, excluded from
every assessment batch and from `GET …/priorities` counts), release health and verdicts (no `release_issues` row, no
session rollup, no `evaluate_release` request), release traffic (no `release_scopes` row or order, no hourly
traffic), flows (no `operation_id` on the occurrence; excluded from a stuck run's session error count), feature
flags, causal links, the flood caps (no unit taken) and the ingest quota (not charged, never dropped — the canary is
the check that ingest works). Feature D's event budget and sampling must exempt `error_events.canary_id IS NOT NULL`
the same way.

### 2. The parts

| Part | Proven by | Missing when | Not applicable |
|---|---|---|---|
| `events` | any event of the release × app | none for `grace` (15 min) after the release first showed up (an uploaded build, a canary, or a first event) | — |
| `sdk_health` | `sdk.health` reports without a failure (the diagnosis's `health_problems`) | a report names a failure (native module absent, CSP block, error overflow) | — |
| `symbols` | an error of this release symbolicated with a set whose release is this release | the app names a set of **another release** (wrong build id — even when that map "resolved"), names a set that was never uploaded while this release's symbols exist under another id, names no set, or the set is invalid | a Node app running its source |
| `trace_link` | app errors / failed requests joined a backend trace (the diagnosis's `trace_link`) | none joined | a backend, or a project without a backend |
| `expected_kinds` | every telemetry kind the previous release of the app sent (≥ 5 of them) arrived | confirmed absent by the gate below | first release, or the previous one sent < 50 events |
| `not_silenced` | SDK reports and not all of them say consent withheld / disabled | **every** report says `consent: withheld` or `enabled: false` | — |
| `canary` | the newest canary of the release arrived **and was grouped** | it expired without arriving | — |

The state: `not_proven` when a **critical** part (`events`, `not_silenced`, `symbols`, `canary`) is missing;
`no_traffic` when nothing arrived yet (within grace) and nothing is missing; `proven` when every applicable part is;
`partly` otherwise (e.g. no canary was sent, or the trace link is missing). Ingest settings cannot silence errors
(errors are never sampled, `max_errors_per_minute ≥ 1`), so `not_silenced` reads the SDK side only.

**Expected kinds and the repeated-looks problem (ADR 0030 §4).** The check runs every minute over growing data; a
kind that is merely rare would sooner or later look absent. The same two-stage rule: absent **at once** only when the
previous release's share predicts ≥ 14 events (P(0) = e⁻¹⁴ < 10⁻⁶); otherwise the first look makes the kind a
**candidate** with the event count of that moment, and only events counted **after** it decide: when they predict ≥ 5
(P(0) = e⁻⁵ < 0.05) and the kind is still absent, it is missing. Counts are kept over non-overlapping windows
(`kind_counts`, `counted_until`), so the confirming data is independent of the candidate look. This part is not
critical: it makes a release `partly`, never alarms.

### 3. Computed by the worker, stored with transition times

One debounced job per project (`evaluate_release_monitoring`, `monitoring_runs.queued_at` like the priority
assessment). It is queued by every release evaluation (so it follows the data), by a canary registration and its
arrival, and by the worker's recovery loop for every project with a release scope, canary or build active in the last
hour (about once a minute). It looks at up to 50 release × apps active in the last 24 hours (scopes with events,
canaries, ready builds, and the ones checked before), reads 24 hours of evidence per app with the diagnosis's own
queries, and writes `release_monitoring` in a short transaction per app: the state, `since` (kept while the state
holds), `live_since`, the summary, and every part with its own `since`. "Since" is therefore real: it is the
evaluation at which the status changed.

### 4. The alarm

When an app is `not_proven`, has traffic (`events` proven) and has been live for `alarm_after` (30 min), the worker
marks the row (`alerted_at`) and fans out the new trigger **`monitoring_unproven`** to the project's rules of that
trigger (environment filter applies): one delivery per rule and release × app ever (dedup key
`<rule>:monitoring:<release>:<platform>:<environment>`), after taking one unit of the project's alert flood cap — over
the cap nothing is queued and the hour's flood alert says so. The payload has no issue and names release, app, state
and the missing parts. `argus alarms` and `GET …/alarms` list the same apps (`monitoring.<project>.<release>.<app>`,
level `alarm`) with the first missing part's fix.

### 5. resolve-check

`POST …/artifact-sets/{set}/resolve-check {frames}` builds a synthetic error of that build and runs the worker's own
planning, artifact lookups (`artifact_resolve`, moved out of the worker so there is one copy) and symbolication: a
frame that resolves here resolves in a real error of the build. JS and Hermes source maps; native (dSYM / ELF) and Java
(R8) frames answer "not supported yet" — their proof is a crash or error of that build (the `symbols` part).

## Not decided here / open

* In the split deployment (ADR 0032) the five routes are `private` (behind the Access login), like `…/diagnose`. A CI
  probe from GitHub Actions / EAS reaches them only with an Access service token, or after the owner decides to class
  the canary routes `machine` (they check their credential themselves). Owner's decision.
* A build that never sends anything is `not_proven` only once Argus knows the release exists (an uploaded build or a
  canary). A release nobody uploaded and that sends nothing is invisible to the server; the CI probe covers it.
* The canary issue is shown in the default issue list (flagged). Hiding it there is a dashboard choice.
* Retention: canaries and `release_monitoring` rows are kept with their project (no expiry job yet); they are small
  (one row per canary / release × app).
