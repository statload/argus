# ADR 0028 — Dashboard investigation screens, alert test messages and a project's share of the alarms

Status: accepted · 2026-11-14 · Scope: G15 (p4-saglamlastirma-kapsam.md), backlog D · Builds on ADR 0007, 0011, 0012,
0013, 0014, 0016, 0019, 0022, 0027

Code: `apps/dashboard/src/{pages,components}` (IssueDetailPage + `components/Investigation.tsx`, `CausalView.tsx`,
`FlowsPage`, `ReleaseDetailPage`, `IntakePage`, `ProcessingPage`, `AlertRulesPage`), `apps/dashboard/src/lib/plain.ts`,
`crates/server/src/{query.rs,jobs.rs}`, `crates/storage-postgres/src/{alerts.rs,ops.rs,jobs.rs}`, migration `0024`,
`crates/worker/src/alert.rs`, `scripts/dashboard-check/`

## Context

Every analysis G15 asks for already had an API (causal graph, impact, coverage, suspect commits, owners, fix attempts and
verification, flows, release verdicts, quotas, drops, integration diagnosis, job metrics), but the dashboard showed none of
them: investigating a failure meant writing API calls. The owner who reads these screens is not a developer and does not
know Argus's internals. Two things a screen needed had no API: sending a test message through an alert rule, and the
alarms of `argus alarms` (ADR 0027 §3), which exist only for the operator, installation-wide.

## Decision

### 1. One investigation screen per issue, read from the existing APIs

The issue page is the investigation: header and impact first, then **"What Argus found"** — one line per lead (the issue
this one is caused by or causes, the earliest linked failure, a failing dependency on the failing path, the suspect
change, the owner of the failing code, a feature-flag association, how much evidence is missing), each with its strength
and a link to its evidence lower on the same page. Below: how it happened (causal chain), stack and context (the existing
event view), dependencies; next to it what is missing (coverage), recent changes and owners, fix and verification,
occurrences, releases, flags, the artifact report and the hand-over downloads (handoff and reproduction Markdown, the
investigation bundle). Every panel loads and fails on its own, so one slow analysis does not hide the others. The browser
computes nothing the server did not state: it orders, filters and words the server's answers.

### 2. Proven, inferred and nearby look different everywhere

One line style per strength, explained by a legend on the screen: **solid** = proven (ids join the two directly),
**dashed** = inferred (ids join them, a step in between was not observed), **dotted** = only recorded next to each other
(never a cause). Hatching keeps the single meaning it already had in the dashboard: evidence we do not have (a span that
never arrived, a gap in the chain). The chain is drawn earliest linked failure first, the focus last, every link labelled
with its strength badge and the rule in words; other occurrences of the same issue and issues already linked are not
repeated under "happened around the same time".

### 3. Plain language through one table

Server codes reach the screen through `lib/plain.ts` (`span_parentage_unverified_hop` → "linked by ids, but the step in
between ended without an error or was not received"; `awaiting_traffic` → "Waiting for enough traffic"). An unknown code is
shown as it is, never hidden. The server's own warnings are still shown verbatim under each panel.

### 4. A test message is an ordinary delivery — `POST /api/v1/projects/{p}/alert-rules/{rule}/test`

Admin key or dashboard writer + CSRF. It inserts one `alert_deliveries` row with `trigger = 'test'` and **no issue**
(migration 0024 drops `NOT NULL` on `issue_id`, with a check that only `test` may lack one) and queues it on the alert lane:
the same worker path, signing, SSRF checks, retries and delivery history as a real alert, so a passing test proves the
real path. The payload names the rule and the project only (`trigger: "test"`, `test: true`, `issue: null`): nothing
captured from an application. Slack and e-mail say "Test message … No issue is affected" and link the rules page. At
most one per rule and wall-clock minute (dedup key `rule:test:<minute>`): `409 test_too_soon`; a disabled rule `409
rule_disabled` (the worker drops deliveries of disabled rules); audit `alert_rule.test`. Alert rules are edited in place
with the existing `PATCH` (the page no longer says a rule cannot be edited).

### 5. A project's share of the alarms — `GET /api/v1/projects/{p}/alarms[?minutes=15]`

Admin key or dashboard writer + CSRF (a read key or a viewer: 403, like `jobs/metrics`). The same rules as `argus alarms`
(`ops::evaluate`) over **this project's** jobs per lane (`lane_stats_of`), its job metrics (`MetricsScope::Project`) and its
errors' symbolication — never another project's or tenant's numbers, and without `disk`: the disk, backups and the worker
container are the operator's (`argus alarms`, `install.sh alarm-check`). The answer says so (`coverage.not_included`, a
warning). The dashboard's **Processing** page shows these alarms, job metrics and dead jobs with re-run; a viewer sees an
explanation instead of an error code.

### 6. Verification against a real server

`scripts/dashboard-check/`: `server.sh` (own Postgres cluster, server + worker, three projects, an owner and a viewer),
`seed.py` (invented but realistic data: two releases of a web app and an API, proven and inferred causal links, flows with
failed and abandoned runs, dependency failures, flags, commits with CODEOWNERS, a fix attempt, unsymbolicated errors,
quota drops, a failing alert target; and 12 000 issues in a second project), `record.py` (the server's real answers become
the dashboard's mock fixtures, `src/mock/recorded/shop.json`, so component tests run against real shapes), `shots.mjs`
(Playwright: every screen in its normal, empty, large and error states, viewer permission states, keyboard-only
navigation of the investigation flow, at 1280 and 390 px; screenshots and `checks.json` in `docs/evidence/`).

## Consequences

- No new analysis: every number on these screens is one the API (and MCP) already returns; the screens cannot drift from
  what an agent sees.
- Issue pages make up to ten requests in parallel. Each is bounded on the server; none blocks the header.
- Routes added to the isolation inventory (`security_isolation.rs`, docs/security.md); `e2e dashboard_g15.rs` covers the
  test message (channel, signature, payload without an issue, once a minute, audit, refusals) and the alarm scope.

## Open

- The causal graph is drawn as a chain per occurrence, not as a free-form graph; `origin` (what started the work) and
  `same_cause` are not drawn yet.
- Flow settings (`PUT …/flows/{name}/settings`, the timeout) and triage settings have no form yet; the triage result is
  not shown on the issue page.
- The investigation screen's lead order is fixed; it is not personalised.
