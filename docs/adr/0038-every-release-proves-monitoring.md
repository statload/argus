# ADR 0038 — Every release proves that monitoring works

Status: accepted · 2026-11-14 · Asked by the owner (a non-developer running a marketplace app, SNK): prevent "we
installed it but we were not getting the errors" · Builds on ADR 0020 (release / build identity, artifact sets),
ADR 0022 (the server's integration diagnosis), ADR 0030 (release health, the repeated-looks gate), ADR 0034 (flood
caps), ADR 0037 (issue priority) · Migration 0031 · Code: `crates/domain/src/canary.rs` (token format),
`crates/storage-postgres/src/monitoring.rs` (canaries, arrivals, canary issue, stored check, queue),
`crates/server/src/ingest.rs` (`recognize_canaries`), `crates/worker/src/process.rs` (canary grouping,
`evaluate_monitoring`), `crates/server/src/monitoring/check.rs` (the judgement, pure),
`crates/server/src/monitoring/mod.rs` (routes, `evaluate_project`, the alarm), `crates/server/src/symbolicate.rs`
(the artifact lookups the worker and `resolve-check` share), `crates/storage-postgres/src/alerts.rs`
(`fan_out_monitoring`), `crates/storage-postgres/src/ops.rs` (`argus alarms` / `GET …/alarms`),
`crates/mcp/src/lib.rs` (`get_release_monitoring`), `crates/storage-postgres/src/maintenance.rs` (retention),
`packages/sdk-node/src/verify.ts` (`handleVerifyRequest`) · Tests: `crates/server/src/monitoring/check.rs` (unit),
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

**Credential.** First the read key, as the contract fixed; since 2026-11-15 also the project's upload key, which is
now the one a build pipeline uses ("The pipeline routes in the split deployment" below). The effect of a registration
is bounded whoever registers it: it relabels at most 10 errors of one release that carry a server-generated secret,
for at most an hour, and at most 50 canaries per project are live at once (429 beyond). Ingest keys are refused (403):
an app must never be able to register one.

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
| `symbols` | an error of this release resolved through the set it names, and that set is ready and not evicted — whichever release the set was first uploaded for (§10) | the app names a set of another release **while this release uploaded a build of its own for the platform** (wrong build id — even when that map "resolved"), names a set of another platform, names a set that was never uploaded (of this project) while this release's symbols exist under another id, names no set, or the set is invalid, not finished, or evicted | a Node app running its source |
| `trace_link` | app errors / failed requests joined a backend trace (the diagnosis's `trace_link`) | none joined (a mobile app: only once one of its requests sent `traceparent`, §9) | a backend, a project without a backend, or a mobile app whose SDK reports `trace_propagation: off` and none of whose requests propagated (§9) |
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
evaluation at which the status changed. The health reports and the trace evidence need every event of the window, so
the window is read once per run for all apps (`diagnosis::read_window`).

### 3a. One app per environment; the environment-less placeholder (2026-11-15)

**Found on the first real deployment** (SNK, release `10b8537a…`, apps node and web, every event `dev-server`):
`GET …/releases/{r}/monitoring` answered four apps — per platform the `dev-server` app, `proven`, and an app with
environment null whose `events` part said "No event from this release has reached Argus in the 21 minutes since its
build was uploaded" (`seen_by: [checked, canary, build]`), `not_proven`. `argus-build verify --release` 0.8.0 reads,
without `--environment`, the platform's app whose environment is null (`appOf` in
packages/build-tools/src/setup/release-proof.ts), so a proof job re-run 20 minutes after the deploy failed with "FAIL
node: events of this release arrive: missing" for a release that was proven.

**Cause** (`monitoring::live_apps`, crates/storage-postgres/src/monitoring.rs). The build upload and a canary
registered without environment know a release × platform but no environment. The first evaluation, before any event,
had nothing to attach them to, so it created and stored the environment-less app (correctly `no_traffic`). Once events
came, the build and canary joined the `dev-server` app — but the stored environment-less row itself came back every
run as a source (`checked`), which was never treated as loose, so it stayed an app of its own that receives nothing and
turned `not_proven` after the grace period. (It never alarmed: the alarm needs traffic, §4, and that row had none;
`argus alarms` needs `events` proven. The read answer and the CI probe were wrong, the alarm was not.)

**The model.** An environment is where a release runs; the facts that know no environment describe the release ×
platform, not a separate deployment.

* **Loose facts**: an uploaded build, a canary registered without environment, and a stored check with environment
  `''` that never counted an event. A loose fact joins every app of its release and platform that has an environment
  or events (their `seen_by` and `live_since` take it: the env app is live since the build was uploaded). A loose fact
  without platform (the web probe registers its canary so) joins every app of its release.
* **The placeholder.** Only while no such app exists do the loose facts stand as one environment-less app (a canary
  without platform joins the release's placeholders then, instead of making one more with platform null). That is the
  honest case and it is unchanged: a build uploaded or a canary registered, nothing arriving in any environment →
  `no_traffic` within grace, then `not_proven` with the same message.
* **Absorbed** once an app of the release × platform with an environment (or with environment-less events — an app
  that reports no environment is a real app) exists: not evaluated, not returned by the routes (and so not by the MCP
  tool or the dashboard), not listed by `argus alarms`, its stored row deleted by the next evaluation of the project.
  The rule exists twice, once in Rust (`live_apps`, what is evaluated) and once in SQL (`monitoring::absorbed`, what is
  listed and deleted), with the same conditions; the SQL one also requires the absorbing row to have been checked
  within a day of the placeholder, the evaluation's look-back, so that nothing the evaluation evaluates is deleted
  behind it.
* **A canary arrival names the environment.** A canary's event is no release traffic (no release scope, §1), but it
  carries the app's environment: the arrival is a source of its own (`canary` in `seen_by`) with the event's
  environment, so a release whose only event so far is the canary has its environment app (its `events` part counts
  that event, as before for a canary registered with environment). The arrival JSON now says `environment`.
* **Two environments of one release** (dev and prod of one SHA) are two apps, each judged on its own: the loose build
  and canary join both; the canary part counts only arrivals from the app's own environment (or without one). A
  canary that arrived from `dev` leaves prod's part `unknown` ("arrived from environment `dev`, not from `prod`", fix:
  run verify against that deployment with `--environment prod`), never `missing` — it was not prod's test.

Why not keep the placeholder and merge its verdict into the env rows, or let it pass once any env row is proven: two
answers for one release × platform is the bug itself, and the 0.8.0 probe (which must not change: SDK 0.8.0 is cut)
picks the null-environment row first whenever one exists. Why not a migration for the rows production holds now: the
read routes already skip an absorbed row whatever wrote it, the evaluation deletes them of a project it checks (every
minute while it is active), and the hourly retention deletes them of every other project — self-healing without a
migration (the highest stays 0035).

**What the unchanged 0.8.0 probe reports.** Release with events in one environment (the SNK case): one app per
platform, the probe (with or without `--environment`) reads it — `pass` when proven, at any age. Nothing arrived
anywhere: the one placeholder per platform — `skip` (`no_traffic`) within grace, then `FAIL <platform>: events of this
release arrive: missing since …` with the message above. Two environments: `--environment` reads its own app; without
it the platform's first app in the list order (newest `live_since`, then environment name) — one of the real
environments, never the placeholder.

Tests: `release_monitoring.rs::a_build_and_canary_without_environment_join_the_environment_the_events_come_from` (the
production sequence, clocks moved 21 and 41 minutes: one row, proven, no alarm, the probe's row passes; list, MCP and
the canary's arrival environment), `…::a_build_and_canary_from_which_nothing_arrives_anywhere_stay_not_proven` (the
honest case: the message, `seen_by [build, canary, checked]`, the probe fails; no alarm without traffic, §4),
`…::two_environments_of_one_release_are_judged_each_on_its_own`,
`…::a_placeholder_row_already_stored_is_absorbed_by_the_read_the_evaluation_and_the_retention` (rows as an older server
wrote them: not listed before any evaluation, deleted by the evaluation and by the retention; a lone placeholder and
one whose sibling is older than a day stay), and `check.rs::a_canary_proves_the_environment_it_arrived_from` (unit).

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
planning, artifact lookups (`symbolicate`, shared with the worker and the reproduction runs: one copy) and symbolication: a
frame that resolves here resolves in a real error of the build. JS and Hermes source maps; native (dSYM / ELF) and Java
(R8) frames answer "not supported yet" — their proof is a crash or error of that build (the `symbols` part).

### 6. The pipeline routes in the split deployment (2026-11-15)

In the split deployment (ADR 0032) the private hostname is behind the Cloudflare Access login, which CI (GitHub
Actions) and EAS cannot pass, so `argus-build verify --release` could not reach the canary, the monitoring state or
resolve-check from where it runs. Not answered with an Access service token: that would be a second secret in CI with
more reach (it opens the whole private hostname at the edge) than the calls need. Instead the same pattern as the
artifact uploads, which already went over the public ingest hostname behind a switch.

**Which routes.** A new class in deploy/routes.tsv, `pipeline`: `POST …/canaries`, `GET …/canaries/{id}`,
`GET …/releases/{r}/monitoring`, `POST …/artifact-sets/{set}/resolve-check`, and `POST …/fix-attempts/report` (the
same problem: CI reports a merge or deploy, ADR 0036), and the three calls of a reproduction runner (`argus repro run`,
ADR 0040: `GET …/issues/{issue}/repro/tests`, `POST …/issues/{issue}/repro/runs`, `GET …/repro/run-requests`; the
run list and run requests stay private). On the private hostname they stay behind the Access login like any private
route. The project-wide `GET …/monitoring` list stays `private`: a pipeline proves its own release.

**One switch.** `ARGUS_INGEST_PIPELINE=on` makes Caddy serve on the ingest hostname exactly those routes, with their own
method only, plus the machine routes under `/v1/` (the artifact and commit uploads), and nothing else: anchored,
one-segment-per-parameter expressions that deploy/test/routes_test.py derives from routes.tsv; the real-Caddy test
(deploy/test/split_caddy_test.sh) checks every route of every class with the switch on, off and under the old name,
plus traversal and look-alike paths. One switch rather than two because they serve one purpose, "what CI needs";
`ARGUS_INGEST_UPLOADS=on`, its old name, keeps working and now serves the same set. That is a widening for an
installation that had turned uploads on: those five routes become reachable there too, each still checking its key.
Off by default (the ingest hostname then serves events and `/health` only); compose passes both names, deploy.sh sets
it with `ARGUS_INGEST_PIPELINE=on|off` and keeps it when unset.

**One credential: the upload key.** CI already holds the project's upload key for source maps and symbols. It now also
takes these eight routes (`auth::authorize_pipeline`; for the reproduction runner `authorize_runner` /
`authorize_test_fetch` in crates/server/src/repro/runs.rs), so a pipeline needs one secret for upload, canary,
read-back, monitoring state, resolve-check, fix-attempt report and reproduction runs. Why it is safe to give it exactly this:

* It reaches nothing else. Every other project route, the project list, the session and `/mcp` answer 403 to it
  (`security_isolation.rs::the_upload_key_reaches_only_the_pipeline_routes`, which walks the whole inventory); it reads
  no issue and no event. Another project's or tenant's upload key gets 404 on these routes, as in the isolation
  probe matrix, which now sends every attacker's upload key to them too.
* What it gets back is about its own release: the canary's arrival (event and issue ids, the top frame of the
  canary's own throw site), the release's monitoring parts (aggregate evidence), the frames it asked to resolve. The
  fix-attempt report with the upload key answers only what was reported (attempt and issue ids, state, change,
  release), not the attempt's notes or its verification. The reproduction runner's calls are the one exception that
  reads issue data: the generated test of an issue (recorded steps and targets, scrubbed at ingest and labelled
  untrusted, ADR 0040), the queue of runs a dashboard writer asked for, and the verdict of the run it reported — what
  a runner must have to do its job, and what a fix key gave it before.
* What it can change is bounded: the canary limits above hold for it (`ttl_seconds` ≤ 3600, ≤ 50 live per project,
  tested with the upload key; ≤ 10 relabelled events per canary). A fix-attempt report can name the release that
  carries a fix, which resolves the issue; a wrong report is undone by the next occurrence (ADR 0036), and an upload
  key could already decide which source lines every event shows, which is the larger power.
* The read key, fix key, admin key and dashboard session keep working on these routes where they did, on the
  private hostname as before.

**The CLI** (`argus repro run` / `argus repro tests`, `argus fix-attempt report`): an API key given (`--api-key` /
`ARGUS_API_KEY`) goes to `ARGUS_URL` as always; without one the upload key in `ARGUS_UPLOAD_KEY` is used, and with a
DSN in `ARGUS_DSN` these calls go to the DSN's host, the ingest hostname of a split deployment (`pipeline_target` in
crates/cli/src/main.rs, unit-tested).

An upload key is bound to one project, so the project in the path must be that project. On the ingest hostname there
is no read API to look a project up, so the probe needs `--project` / `ARGUS_PROJECT` there.

**The probe** (packages/build-tools/src/setup/release-proof.ts) sends the pipeline calls to the DSN host with
`ARGUS_UPLOAD_KEY` (else `ARGUS_API_KEY`), and asks `ARGUS_URL` only whether its read API answers with a read key;
behind Access (or with no read key) the two hints that need it are skipped (an ordinary issue that an error of another
release became; the browser → backend trace, which the server's own `trace_link` part covers). With one host
(`ARGUS_URL` unset or equal to the DSN host) every call goes there as before. A DSN host that answers its proxy 404
hands the call to `ARGUS_URL`; when that is behind Access too, the probe fails at its first call and names
`ARGUS_INGEST_PIPELINE=on`. A server that refuses the upload key here (older than this change) is asked again with the
read key, if one is set. Keys are never printed. A release name with a `/` in it does not pass the ingest hostname's
one-segment match (Caddy matches the decoded path, so `%2F` is a second segment): its monitoring state cannot be read
from CI in the split deployment (the probe then names the switch); release names in Argus's own examples and tools
have no `/`.

### 7. Retention (2026-11-15)

The tables stay bounded through the existing retention (`Db::retention_tenant`, the worker's hourly maintenance, in
the same tenant transaction as the other small tables; `monitoring::retention`, counted in `CleanupReport.monitoring`
and the maintenance log line):

* **Canaries** that expired more than 30 days ago go with their arrivals. 30 days is the error retention: the
  canary's own error event (and the `top_frame` / grouping its arrival shows) goes then too, so a canary row would
  only point at nothing. A release still live after that shows its canary part as "no test error was sent" (unknown,
  not missing, no alarm) until CI sends a new one.
* **Stored checks** (`release_monitoring`) of a release × app not evaluated for 14 days go: that is the timeline
  retention, the evidence the check was judged on. The newest release of each app (environment × platform) stays
  whatever its age, because it is the next release's baseline for `expected_kinds` (`previous_profile`): an app that
  ships once a month still compares with its last release. So the table holds the live releases plus one row per app.
  A release that comes back after its row went is checked as new (and could alarm once more). An absorbed
  environment-less placeholder (§3a) goes whatever its age.
* **The queue row** (`monitoring_runs`, one per project) of a project with nothing queued that last ran 14 days ago
  goes; `request` creates it again on the next change.

No new index: migration 0031 already has `canaries_retention (tenant_id, expires_at)` and
`release_monitoring_retention (tenant_id, evaluated_at)`; the "newer release of the same app" test uses the primary
key. Tested in `release_monitoring.rs::retention_removes_old_canaries_checks_and_queue_rows_keeps_recent_ones_and_each_apps_baseline`
(old rows go, recent ones and each app's baseline stay, another tenant's old rows stay until its own run).

### 8. A Node service without Next.js (2026-11-15)

The probe made the app throw through the check route `setup --with-verify-route` generates, which only exists in a
Next.js app. A plain Node service (an `http` server, Express, a worker with a health port) now gets the check from
`@getargus/node`: `handleVerifyRequest(req, res, next?)`, one line first in the request handler
(`if (handleVerifyRequest(req, res)) return;`) or `app.use(handleVerifyRequest)`. On `GET /api/argus-verify?nonce=<token>`
it reports one error carrying the token through the SDK (the token kept as the route template keeps it) and answers
500. It does nothing — returns false, calls `next()` — for every other request, and for every request while
`ARGUS_VERIFY` is not `1` or the SDK is disabled, so the app answers as it always does (its own 404). It never throws,
installs no process listener and changes no exit code.

Why the SDK reports the error instead of throwing it out of the handler: in a plain `http` server an exception out of
a request handler is an uncaught exception that ends the process; the check must never change the app's behaviour. So
it proves that the running service's SDK has the DSN and release and that its events arrive and are grouped as the
canary — not that the app's own error handling reaches Argus (the server's `events` / `symbols` parts judge the app's
real errors). Why the same path: the probe and the Next.js route already agree on `/api/argus-verify?nonce=`, so the
probe needs no option for the common case; `--check-path` names another path (an Express mount
`app.use('/internal', handleVerifyRequest)`, which strips its prefix, with `--check-path /internal/api/argus-verify`).
One function instead of a handler factory: it is the Express middleware signature too, and every export lands in
both builds and both declaration files of a package that is now 235 bytes under its tarball budget (112 405 of
112 640 bytes; 387 313 of 394 240 unpacked).

The probe: without a Next.js check route in `--dir`, `--platform node` still registers the canary and calls the app;
the source-line check is skipped with the reason (the canary's line is the SDK's, not the build's). The web part still
needs the Next.js check page. Tests: `packages/sdk-node/test/verify.test.ts` (a real `http` server: the canary error,
inert without the switch, with a disabled SDK or none, middleware and a mount, never throws, no listener added),
`packages/build-tools/test/release-proof.test.ts` (proven without a route at `--check-path`, the 404 naming both ways),
and the `plain-node` case of `scripts/release-proof-real-e2e.sh` (a real server, worker and SDK).

### 9. An app that does not propagate traces (2026-11-15)

The first real Android store build (Expo SDK 57 / React Native 0.86) sets `tracePropagationTargets: []` on purpose:
its requests go to hosts that are not the project's backend, or the owner does not want `traceparent` on them. Its
failed requests were still spans of their own (`trace_propagated: false`) and the errors made from them carried those
trace ids, so the whole-project evidence read "N traced app errors, none joined a server trace" and the part was
`missing`; `argus-build verify --release --platform android` printed FAIL for "browser / app requests join the backend
trace". No backend could have continued those traces: there was nothing to join.

A browser propagates to its own origin by default, so its link is judged as before. A mobile app sends `traceparent`
only to its targets, so its link is judged on its own platform's evidence (`trace_links` → `by_platform`): errors
made from a request whose ids never left the device are left out (`unpropagated_errors`), and requests are counted by
`attributes.trace_propagated` (`requests_propagated` / `requests_not_propagated`). Then:

* a request of the app that sent `traceparent` (or an app error whose trace the backend continued) is evidence of
  propagation: the link is judged as before on the app's own errors and failed requests, and a request that propagated
  and did not join is still `missing`;
* no such evidence, and the SDK reports `trace_propagation: "off"` (`@getargus/react-native` since
  0.8.1: `targets` when `tracePropagationTargets` is non-empty and a request API is instrumented, `off` otherwise):
  `not_applicable`, "this app does not propagate traces: nothing to join";
* no such evidence and no capability (an older SDK): `unknown`, never `missing` — an SDK that cannot say whether its
  list is empty gives no evidence either way.

The server part works with every SDK version (`trace_propagated: false` is sent since the network collector exists),
so it can be deployed before the SDK release: an 0.8.0 app with `tracePropagationTargets: []` becomes `unknown`, the
next SDK makes it `not_applicable`. The diagnosis (`GET …/diagnose?platform=ios|android`) applies the same rule and
reports the not-applicable and unknown cases as `unknown` (a diagnosis check has no not-applicable status). The probe
of the next build-tools shows a `not_applicable` trace link of an app as a skipped line with the server's reason and
does not fail `--strict` on an app's `unknown` one; a `missing` link still fails. Tests:
`crates/server/src/monitoring/check.rs` (`an_app_link_is_judged_on_whether_its_requests_propagate`),
`crates/e2e/tests/release_monitoring.rs` (`an_app_that_does_not_propagate_traces_has_no_link_to_prove`: real ingest,
worker and SQL, the three cases and the diagnosis), `packages/sdk-react-native/test/network.test.ts`,
`packages/build-tools/test/release-proof.test.ts`.

Not changed: the web and the unscoped diagnosis (all client platforms together) keep the whole-project evidence; the
per-platform split is only used for `ios` / `android`.

### 10. One build, several releases (2026-11-15)

Production (project snk): the deploy pipeline builds the web image once per content and deploys the same image for a
later commit that does not touch the web app. The release name is the deploy commit and reaches the app at runtime;
the artifact set id (`next-<id>` / `next-<id>-node`) is fixed when the image is built. So release B (`bc2425dc…`) ran
the build whose sets were uploaded when release A (`52cd7489…`) was built. Its errors resolved to source lines (the
canary's too), yet `symbols` was `missing` — "the symbols uploaded under that id belong to release `52cd7489…`, not
`bc2425dc…`" — and `argus-build verify --release B` printed FAIL for node and web: every deploy of a commit that
leaves the web app unchanged turned the proof red. Cause: `monitoring/check.rs` `symbols` held any named set whose
`artifact_sets.release` differed from the checked release against it, before looking at whether it resolved.

**Rule.** The identity of a build is the artifact set id its events name, not the release label. One build may
legitimately serve several releases: the same image deployed for a later commit, a rollback to an older commit with
the same build, the same build promoted from staging to production under another name. What "symbols of this exact
build" proves is that **the set the release's events name exists in this project, is ready, is not evicted, and
resolved a real frame of this release's errors**. The release recorded on the set at upload is evidence, shown, not a
mismatch: the part is `proven` with the sentence "This release runs build `X`, whose symbols were first uploaded for
release `A`; they resolve its errors." and `evidence.same_build_as: [{artifact_set_id, first_uploaded_for_release,
uploaded_at}]`.

**Still missing** (each with a test):

* *Wrong build id.* This release uploaded a build of its own **for this platform** and its errors name a set of
  another release: the id baked into the app is not the build that was uploaded, so the older map prints wrong lines
  even when it "resolves". (A build of its own for another platform — the node side changed, the web app did not — is
  no reason.) The release cannot tell this from image reuse otherwise: until this amendment the e2e case
  `a_wrong_build_id_is_named` was built as "release 2 names release 1's set, uploads nothing" — which *is* image
  reuse; it now also uploads release 2's own build, the case that is really wrong.
* The app names a set that was uploaded for another platform (a web app naming a `node` set).
* The named set does not exist **in this project** (the facts join `artifact_sets` on `project_id`: the same id in
  another project of the tenant, or in another tenant, never counts), was never finished (`pending`), is `invalid`,
  or was evicted by the artifact quota — an evicted set fails even when it resolved earlier errors, because the next
  ones cannot be read (its own release included).
* The app names one id while this release's symbols were uploaded under another, or names none (as before).

**Retention.** The artifact quota (ADR 0034 §3) evicted builds "of releases without events" first, keyed by the release
the set was uploaded for: the build release B still ran could go as the build of old release A. Now a set is **in
use** when its release had events in `protect_active_days` *or* an error of any release named it in that window
(`artifact_sets.last_named_at`, migration 0036, written by the worker when it groups an error, at most about once an
hour per set, a plain `UPDATE` that locks nothing when there is nothing to write). Sets in use go last, like those of
active releases; the upload answer's `release_active` means "in use".

**What else was checked for release-keyed symbols.** `GET …/artifact-sets/{id}/resolve-check` and the resolver
(exact identity, never "closest release") are keyed by the set id alone; the diagnosis `symbolication` checks and the
artifact diagnosis report group by the event's release and the named set and show the set's release as information;
the dashboard's release page, Data intake and the Today line show the server's parts (the proven list now also shows a
proven part's sentence); the MCP tool returns the stored check. Commit data (`POST /v1/releases/{r}/commits`, suspect
commits) is keyed by release on purpose — "one release name identifies one commit" — so release B has commit data
only when its pipeline runs `argus-build commits` for B (it needs no build); not changed here.

**The published probe.** `argus-build verify --release` 0.8.1 is unchanged (`packages/*/src` untouched): it reads
`GET …/releases/{r}/monitoring` and prints PASS for a `proven` app, FAIL with the server's reason for each `missing`
part. Against the fixed server: release B of the sequence above → PASS (its own canary's source-line step passes as
before); the wrong build id, another platform's set, an evicted, unfinished or foreign-project set → FAIL
`symbols of this exact build exist and resolve: missing since …` with the reason above.

Tests: `crates/server/src/monitoring/check.rs` (`a_build_is_identified_by_the_set_its_events_name_not_by_the_release`),
`crates/e2e/tests/release_monitoring.rs` (`a_later_release_running_the_build_of_an_earlier_one_is_proven_by_that_builds_symbols`:
the production sequence through real ingest, worker, pipeline route, MCP and resolve-check, and the 0.8.1 probe's
verdict; `a_wrong_build_id_is_named`; `a_build_of_an_earlier_release_proves_nothing_when_it_is_gone_not_ready_or_not_this_projects`),
`crates/e2e/tests/artifact_quota.rs` (`a_build_a_newer_release_still_runs_is_kept_like_the_build_of_an_active_release`),
`apps/dashboard/src/test/monitoring.test.tsx`.

## Not decided here / open

* Whether `ARGUS_INGEST_PIPELINE` should be on by default on a split install: off keeps the ingest hostname at "events
  only" unless the owner asks; on would make the release proof work in CI without a server step. Owner's decision.
* A build that never sends anything is `not_proven` only once Argus knows the release exists (an uploaded build or a
  canary). A release nobody uploaded and that sends nothing is invisible to the server; the CI probe covers it.
* Such a release does not alarm (§4 needs traffic: a store build in review or a build uploaded long before it is
  deployed must not page anyone); its signal is the failing `argus-build verify` in CI and the `not_proven` row.
  Whether an expired canary that never arrived, with no traffic anywhere, should alarm too is the owner's decision
  (2026-11-15, §3a).
* The canary issue is shown in the default issue list (flagged). Hiding it there is a dashboard choice.
* Retention periods (§7) follow the error and timeline retention; whether a release live for more than 30 days should
  keep its canary as proof (instead of asking CI for a new one) is the owner's choice.
