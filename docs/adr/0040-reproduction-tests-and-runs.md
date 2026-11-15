# ADR 0040 — From a production error to a working regression test: interactions, generated tests, runs judged by fingerprint

Status: accepted · 2026-11-15 · Scope: owner request "from a production error to a WORKING regression test" (backlog §E) ·
Builds on ADR 0014 (coverage and reproduction), 0015 (flight recorder), 0016 (dependency context), 0030 (relevant traffic, fix
verification), 0035 (grouping v2), 0036 (reproduction map, followability)

Code: `packages/sdk-browser/src/collectors/interactions.ts`, `packages/sdk-core/src/{recorder,client}.ts` (class `interaction`,
`ArgusClient.interaction`), `crates/server/src/repro/{interaction,generate,runs}.rs`, `crates/server/src/repro/runtime.mjs`,
`crates/server/src/symbolicate.rs` (artifact lookup shared with the worker), `crates/storage-postgres/src/repro_runs.rs` and
migration 0035, `crates/cli/src/{repro_run.rs,repro_harness.mjs}`, `crates/fix-runner/src/{argus,run}.rs` (`ARGUS_REPRO_DIR`),
`apps/dashboard/src/components/Reproduction.tsx`.
Proof: `packages/sdk-browser/test/interactions.test.ts`, `crates/server/src/repro/{interaction,generate,runs}.rs` unit tests,
`crates/e2e/tests/repro.rs` (`a_recorded_session_becomes_a_regression_test_and_only_its_own_failure_reproduces_it`),
`crates/e2e/tests/security_scrub.rs` (interaction targets and typed values in the corpus), `crates/e2e/tests/security_isolation.rs`
(five routes), `apps/dashboard/src/test/g15.test.tsx` ("reproduction block"), and the measurement in
`docs/evidence/repro-runs-2026-11-15/`.

## Context

ADR 0036 produced a recipe and, with a per-project reproduction map, a runnable Playwright skeleton; `reproduction.status` was
always `not_run`. Following three recipes in a real browser (docs/evidence/g14-repro-followability-2026-11-14) showed that none
was followable as written, because **the click that triggered the failure is never recorded**. Nothing ran a generated test, and
nothing could tell a test that fails for the production reason from one that fails for any other.

## Decision

### 1. Interactions in the flight recorder, value-free (browser)

The browser SDK records `ui.click` (also taps), `ui.submit`, `ui.input` (a committed field change) and `ui.key` (Enter, Escape,
Tab, arrows; never a character) as `domain` events in a new recorder class `interaction` (30 entries / 16 KiB), held like
breadcrumbs and sent only when something fails: with an error, or (this class alone, once) ahead of a request that got
no answer or a 5xx when no error came with it (wire-v1 §9.2). The target is described, never its content:

* `tag`, `role` (explicit or implicit), `test_id` (`testIdAttribute`, default `data-testid`), `href` (route shape of a same-origin
  link), `selector` (nearest test id / stable id, else up to three levels of `tag[name]` / `tag[type]` with `:nth-of-type` when the
  parent has several of that tag);
* `name` only from wording the app's code wrote: `data-argus-name`, `aria-label`, the field's `<label>`, the value of a submit /
  button input, the text of a button / tab / menu item / checkbox / radio / switch. **Never** link text, cell text or any other
  page text (user-generated content lives there). At most 48 characters, no run of three digits (ids, prices, phone numbers),
  no `"` / `\`. The scrubber's rules apply on top (SDK and server).
* `ui.input`: `input.kind` (the input type) and `input.length` (`empty`, `1-8`, `9-32`, `33-256`, `257+`); a password or file input
  its kind only. The typed value is never read beyond its length.
* Not recorded: anything inside `[data-argus-ignore]`, untrusted (scripted) events, `contenteditable`. Off with
  `collect.interactions: false`; installed only while the client is active (disabled and consent-withheld clients install nothing).

The server re-checks every field against the grammar the SDK produces (`repro::interaction`): what fails is dropped, never
repaired. This is the one exception to "no attribute value enters a recipe", and it is bounded by that grammar.

Cost (measured): `init` + `captureException` bundle 33 083 → 34 397 bytes gzip (+1 314), `@getargus/browser` tarball 50 651 →
54 367, `@getargus/core` 162 492 → 162 875; budgets raised in their own commit with the reason (docs/releases/sizes.md). CPU: 8.9 µs
per recorded interaction (describe 4.9 µs + record), headless Chromium on the measuring Mac; memory: at most the class budget
(30 entries, 13 KiB measured at the cap).

React Native: **done since ADR 0042** (2026-11-15, owner decision 4 below): `<ArgusTouchBoundary>` around the app's
root reads the touch's fiber for `testID` / `accessibilityLabel` / role, fails closed, and sends the same events; a
mobile recipe lists the taps and `…/repro/tests` gives a Maestro flow that Argus does not judge.

### 2. The generator: layers, data, a manifest

`GET …/issues/{issue}/repro/tests[?session=]` returns files and a manifest (`argus.repro_manifest` v1):

* `argus-repro-<n>.steps.mjs`: the recipe as **data** (`RECIPE = JSON.parse(<one string literal>)`) and one helper call per step
  (`open`, `route`, `click`, `fill`, `press`, `submit`, `request`, `stage`, `offline`, `mapped`, `skip`). Every captured string
  is inside that literal or a one-line comment (line terminators, including U+2028/9, removed); the only verbatim code is the
  project's own reproduction map (ADR 0036).
* `argus-repro-<n>.spec.mjs`: a `@playwright/test` regression test that **fails while the failure recurs** and passes once it is
  fixed (`expect(result.recurrence).toBeNull()`), so it can be kept in the app's suite.
* `argus-repro-runtime.mjs`: the same file for every issue: locators (config override, then test id, role + name, label, the
  recorded selector, in the project's order), placeholders of the recorded kind and length, the app's own Argus SDK batches
  intercepted and answered (`/v1/events`; nothing is forwarded), page errors, requests and their traces observed.
* `argus-repro.config.json.example`: what only the app can supply, **never sent to Argus**: base URL, concrete route parameters,
  field values, target overrides (`targets[<target key>]: { testId | role + name | label | text | css }`), `storageState` for a
  signed-in session. Selector order and test id attribute per app: `PUT …/settings/repro` `selectors`. Nothing generated is edited.
* The manifest says for each step whether it is `recorded`, `inferred` (a route reached by the interaction before it, a submit that
  follows a click), `mapped`, `staged` or not driven, which values were withheld, which fixtures are needed, which faults are staged,
  every target with its override key, the failure matcher, the assumptions, and the verdict rule.

Fault staging: a request that got **no answer** in production (refused, offline, blocked chunk) is made to fail the same way
(`page.route … abort`), armed from the interaction before it; `faults: "none"` turns it off. A request answered 4xx / 5xx is not
mocked: the backend has to produce it.

### 3. Runs, and one definition of "the same failure"

`argus repro run <issue> --base-url <build>` (CLI; CI; fix key, or the upload key: the three runner routes are
`pipeline` routes, served on the ingest hostname in the split deployment, docs/adr/0038 §6) writes the files, runs them in a fresh headless Chromium with its
sandbox on, through the app's own Playwright (`--project-dir`), and posts what it observed to `POST …/issues/{issue}/repro/runs`.
Argus decides:

* every observed error event (the app SDK's own, else the page error as a wire event) is validated and scrubbed as at ingest,
  symbolicated with the project's artifacts (`argus_server::symbolicate`, now the worker's lookup too) and fingerprinted with the
  issue's grouping version (ADR 0035). **`reproduced`** only when that fingerprint is this issue's;
* a backend failure (the issue's events are not the browser's) is reached through the client session whose request shares its
  trace; the run gives each page load a fresh `traceparent`, and the backend's own report in the run's traces, grouped by the
  worker like any occurrence, decides;
* **`failed_differently`**: the run failed with another issue's failure or one no issue has, or without an error;
* **`passed`**: the steps ran as recorded and the failure did not occur;
* **`blocked`**: a step could not be carried out (`selector`, `fixture`, `auth`, `runner`), the path was not followed (`path`: a
  target several elements answered, a step whose effect was not seen) and nothing failed, the stack could not be symbolicated for
  the build under test (`symbols`), or a backend failure whose backend reported nothing in the run's traces (`backend_unobserved`).

Only `reproduced` is called a reproduction — in the recipe (`reproduction`), the handoff summary, MCP `get_repro_recipe` (the same
document), the dashboard and the runs API; every other status reads "Not reproduced: …". A run that reproduced on a path that
differed says so in `evidence.path`. Runs are stored per issue (migration 0035) with their evidence as fingerprint components and
message templates, never raw messages.

### 4. After a fix

`argus repro run --verify-fix [--fix-attempt <id>]` against the build that carries the fix: `fix-verification` then carries
`reproduction_test` (`passes_on_fixed_build` / `still_reproduces` / `inconclusive`), labelled as an extra signal; production
traffic (ADR 0030) stays the authority. The fix runner hands the generated tests to the agent (`ARGUS_REPRO_DIR`, read-only).

### 5. "Run again" without SSRF

A dashboard writer may queue a run (`POST …/repro/run-requests`) only for an origin a project admin allowed
(`PUT …/settings/repro` `runner.allowed_base_urls`: http(s) origins, no path, credentials or query; at most 20); at most 10 wait.
A runner the project operates picks them up (`argus repro run --queued`, fix key). **The Argus server never runs a test and never
connects to the URL.** Requests and their origin are audited (`issue.repro_run.request`).

## Measured (docs/evidence/repro-runs-2026-11-15)

Every case the two browser apps produce with a known cause, driven by real (trusted) input in headless Chromium against a local
Argus (this branch, Postgres 18), then generated and run with `argus repro run` against the real app:

| Round | reproduced | failed differently | passed | blocked | not generated |
|---|---:|---:|---:|---:|---:|
| 1 (first generator) — 16 cases | 12 (2 on a diverged path) | 0 | 0 | 1 | 2 (+1 not measured) |
| 2 (after the fixes below) — 16 cases | 15 | 0 | 0 | 1 | 0 |
| 3 (interactions also with a failed request; rebased on main 149798e) — 16 cases | **16** | 0 | 0 | 0 | 0 |

Fixed between the rounds: a target without test id, id or usable name was `p > button` (eight buttons; "Fetch → 404" loses its
name to the three-digit rule) — the selector now carries `:nth-of-type`; a refused chunk was waited for, not staged — network
errors are staged; a backend failure had no session — its client session is found through the trace and its own report decides;
a page load carried no trace — the run adds one. Controls: the test of the TypeError against the fixed build `passed` (and as a
fix check `passes_on_fixed_build`); against a build throwing a RangeError `failed_differently`; the handled SyntaxError, still in
the fixed build, `reproduced`.

## Limits (stated, not hidden)

* Interactions travel with a client error or a failed request (no answer / 5xx). A backend failure that answers 2xx–4xx
  with no client error (an RSC payload carrying the error) still leaves the click in the browser.
* Auth walls: a signed-in session needs `storageState`; without it the run is `blocked (auth)`.
* Data-dependent failures: route parameters and stored state are fixtures; a field value is a placeholder of the recorded kind and
  length unless `values` supplies one.
* Timing / races: steps wait for effects, never for recorded delays; a race reproduces by chance.
* Third-party iframes and cross-origin frames: not recorded, not driven.
* Native-only crashes: no interaction capture beyond what the JavaScript recorder held. React Native: taps and text
  fields with `<ArgusTouchBoundary>` (ADR 0042); the mobile recipe is a checklist with those steps plus a Maestro flow,
  neither run nor judged by Argus.
* Backend failures without any client session (jobs, cron, BullMQ, pure API traffic): no test is generated. A server-side test layer
  (vitest / jest / node:test + supertest or the tRPC caller, with the input shape and dependency faults staged) is designed in the
  manifest's terms but **not built**: it needs the input shape, which the Node SDK does not capture (deliberately; see decisions).
* A run against a build that reports to the same project counts its errors as occurrences (as any test traffic would): point the
  build under test at its own environment.

## Owner decisions

1. Interaction capture on by default in `@getargus/browser` (as built), or opt-in.
2. The budget raise (core 161 KiB, browser 54 KiB tarball, bundle 34.5 KiB gzip), or a separate entry point that keeps the default
   bundle where it was.
3. Decided 2026-11-15 (coordinator, reversible): interactions also go with a failed request (no answer / 5xx), once, nothing but
   that class; capture stays on by default (decision 1).
4. React Native: a touch boundary that reads React's fiber tree for `testID` / `accessibilityLabel`, or an explicit API only.
   Decided 2026-11-15 (owner: "do it for mobile"): the touch boundary, fail-closed — ADR 0042.
5. Node SDK: capture the input shape of a failed tRPC call / BullMQ job (keys, types, sizes; values only for fields the app marks
   safe), the prerequisite of the server-test layer.
6. The reproduction routes are `private` in the split deployment (as fix attempts are); a CI runner outside Access needs `machine`.
