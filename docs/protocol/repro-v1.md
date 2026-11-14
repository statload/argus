# Reproduction recipe v1

Status: stable for `schema_version: 1` · Decision record: `docs/adr/0014-coverage-and-reproduction.md`
JSON Schema: `docs/protocol/repro-v1.schema.json` (validated against real server output in `crates/e2e/tests/repro.rs`)
Code: `crates/server/src/repro/`

A recipe is one self-contained document a developer or a coding agent can follow to **try** to reproduce a failure.
It is distilled from the events one failing session recorded. **It is not a deterministic replay**: inputs, the UI
interactions between recorded events and the state from before the session were never captured, and the document
never says its steps are sufficient. When the timeline is too thin the answer is `no_usable_recipe` with the reason.

## Getting it

| | |
|---|---|
| HTTP, issue | `GET /api/v1/projects/{project}/issues/{issue}/repro[?session=<uuid>][&format=json\|markdown]` — read, admin or fix key |
| HTTP, session | `GET /api/v1/projects/{project}/sessions/{session_id}/repro[?format=json\|markdown]` — up to the session's newest error or crash |
| Markdown | `?format=markdown` → `text/markdown`, the same content, the skeleton in a fenced block |
| MCP | `get_repro_recipe { issue_id? , session_id?, project? }` (read-only, JSON) |
| CLI | `argus repro <issue> [--session <uuid>] [--format markdown\|json]` — Markdown by default; `json` prints the document without the envelope |

For an issue, Argus picks among its newest three failing sessions inside the timeline retention (14 days) the one
whose timeline yields the most distinct steps; `?session=` names one instead (a session that is not a failing session
of the issue is `404`). Another tenant's issue or session is `404`, like a missing one. The JSON answer is the usual
envelope with the document in `data`; `coverage` repeats `status`, `confidence`, `steps`, `sessions_compared`.

## Versioning

`schema` is always `argus.repro`; `schema_version` is `1`. Within version 1 fields may be added, never removed,
renamed or re-typed. Readers ignore unknown fields and refuse an unknown `schema_version`.

## The document

| Field | What it holds |
|---|---|
| `source` | `issue_id`, `issue_short_id` (null for a session recipe), `session_id`, `failure_event_id`, `selected_by`: `richest_of_newest_failing_sessions \| requested_session \| session \| no_failing_session_available` |
| `status`, `reason` | `recipe`, or `no_usable_recipe` with the reason (no session, expired or empty timeline, server-side failure, no error in the session) |
| `not_a_replay` | The sentence above, in the document itself |
| `confidence` | `level`: `high \| medium \| low`, `reasons`, the compact coverage model of the failing session under `coverage`, and `rule` (below) |
| `environment` | `platform`, `runtime_class` (`browser \| mobile \| server \| unknown`), `release`, `environment`, `os`, `device_class` (model, arch, API level), `app` (version, build, OTA update), `build` (`artifact_set_id`, its status, `git_sha`). `feature_flags`: `status: captured` with `flags: [{ flag, variant }]` — the flag evaluations the failing event carried (wire-v1 §3.2: the set in effect when it failed; variants as text) — or `not_captured` with `flags: []` when the event carries none. The list says what to set when reproducing, not which flag matters: that is `GET …/issues/{issue}/flags`. `locale`, `timezone` (`value`), `browser` (`name`, `major_version`) and `connection` (`value`, the effective connection type when the SDK started) are `captured` when the failing event's `device` carries them (the browser SDK sends them since reproduction context, wire-v1 §3), else `not_captured` with the reason; mobile connectivity is not captured by any SDK yet. `network_changes` is `captured` with the list when the session has `lifecycle` events named `network.*`, else `not_captured` |
| `preconditions` | `authentication`: `signed_in \| anonymous \| unknown` — never who; `entry_route`; `prior_navigation` (route shapes, in order); `session_start_in_window` |
| `steps[]` | Oldest first. `n`, `kind` (`navigate \| lifecycle \| network_state \| operation \| action \| request \| error`), `action` (a sentence), `detail` (structured: route, operation, method, host, status, attribute key names), `outcome`, `repeat`, `collapsed` (`repeated_poll` or null), `relation_to_failure` (`linked_to_failure \| not_linked_to_failure`), `in_all_compared_sessions` (null for a single sample), `evidence_ref` and `evidence_refs` (`event:<id>`) |
| `failure` | `exception_type`, `message` (values masked), `handled`, `fatal`, `mechanism`, `error_code`, `at` (`file`, `line`, `function`, `resolution: resolved \| as_reported`; null without a usable source location, then `at_note`), `operation`, `request` (the failed request nearest to the failure: method, host, route, status, `linked_to_failure`, `linked_by`, `backend_handling_observed`), `dependency_calls[]` (added within version 1, ADR 0016: the failed PostgreSQL / Redis / HTTP calls the causal graph links to the failure — `ref` (`dep:<fingerprint>`), `system`, `operation`, `target`, the literal-free `shape`, `error_class`, `link: proven \| inferred`; empty when none was found or the occurrence was not examined; never a parameter value), `evidence_ref`. Null when the session has no error |
| `expected` | `status: derived` with `statement`, `basis` and `evidence_ref`, or `not_derivable` with the `basis`. `source` (added within version 1): `same_session` when the failing operation completed earlier in the same session (`evidence_ref`: that result's `event:<id>`) — this wins; else `flow_statistics` when the operation's run is counted as a flow (ADR 0013): derived when the flow completed at least 20 runs and at least half of its settled runs in the failing event's environment + platform over the last 7 whole days, all releases (`evidence_ref`: `flow:<name>`), otherwise `not_derivable` saying why; `null` when neither applies. With `flow_statistics`, `statistics` holds the counts (`flow`, `environment`, `platform`, `days`, `from`, `runs`: settled / completed / failed / cancelled / abandoned, `sessions`: settled / completed). The counts come from operation events, which sampling and quotas thin: the share is the claim |
| `data_requirements[]` | Abstract sentences: a test account, a value for a route parameter that exists, valid input for an operation naming the attribute **keys** the app recorded. Never a value |
| `variation` | `status`: `single_sample` or `compared`; `sessions_compared`, `sessions`, `common_steps`, `incidental_steps` (with `seen_in_sessions`), `only_in_other_sessions` (step keys), `note` |
| `denoising` | `events_read`, what was `dropped` (provably unrelated requests with refs, vitals reports, internal spans, bookkeeping, earlier steps of a long session, `after_the_failure`: what the failing runtime — or another runtime of the same client platform, same device clock — did after the failure) and the `rules` |
| `unknown[]` | What a reader must not assume: sufficiency, inputs, UI interactions, earlier state, flags (when `environment.feature_flags` is `captured`: only the flags the application does not declare to the SDK), timing |
| `test_skeleton` | `kind`: `playwright_test` (web, when the project's reproduction map covers every step that needs the app's own code, the failure trigger and its assertion, and names a base URL), `playwright_pseudocode` (web, otherwise; `missing_keys` lists the map entries still needed) or `manual_checklist` (mobile), `notice`, `text` (plain text). Null for a server and when there is no recipe. Each step carries its `key` (`navigate:<route>`, `request:<METHOD> <host><route>`, `action:<event>`, `operation:<name>`, `network_state:network.offline`, …): the map's keys, plus `failure:<exception type>` (or `failure`) and `failure_assertion`. Map: `GET / PUT /api/v1/projects/{project}/settings/repro` (admin) — `{ base_url, actions: { <key>: "<one line of Playwright code>" | "" (happens by itself) }, failure_assertion }`; unhandled errors are asserted from page errors without one (ADR 0036) |
| `reproduction` | `{ status: "not_run", statement }`, always: Argus distils recipes and writes tests, it never runs them, so nothing it serves says a failure was reproduced — a test that passes against the app is the proof, and only the project runs it |
| `untrusted` | `notice` and `fields`: every field built from captured text |
| `evidence_refs`, `warnings` | As everywhere |

## Steps and de-noising

* A `navigate` step is a route change; `lifecycle` an app start, background or foreground; `network_state` a
  `network.*` lifecycle event; `operation` a business operation (`<name>.started`, with its result folded in as
  `outcome` and `detail.error_code`); `action` any other domain event (`track`, breadcrumb); `request` a client
  request; `error` an earlier error in the same session.
* Not steps: session bookkeeping, SDK health reports, vitals reports (`web_vitals`, `app_start`, `screen_vitals`),
  internal spans. They are counted under `denoising.dropped`.
* Consecutive repeats of one step are one step with `repeat`. A request that succeeds three times or more is a poll:
  one step at its first position, `collapsed: repeated_poll`.
* A request is dropped **only when provably unrelated**: a `GET` or `HEAD` outside any operation that the causal
  graph (ADR 0011) saw completing on both sides without a failure, sharing no trace, operation or request id with
  the failure. Every other request stays, labelled. `not_linked_to_failure` does not mean "not needed".
* At most 40 steps are listed (the last ones); earlier ones are counted.

## Which request failed

`failure.request` names one request, in this order of preference:

1. `linked_by: error_span` — the request the error **came from**: the SDK proved it and stamped the error with that
   request's `trace_id` + `span_id` (wire-v1 §3, "Client requests and the errors they cause"). Its step carries
   `detail.source_of_failure: true`. It need not have failed: an error can reference the response of a `200`.
2. `linked_by: shared_id` — a failed request that shares a trace, operation or request id with the error.
3. `linked_by: null`, `linked_to_failure: false` — the last failed request before the error. Nothing links them; an
   error that merely follows a failed request is correlation (ADR 0011).

## Confidence

`confidence.level` is the coverage score of the failing session (ADR 0014), capped:

| Cap | When |
|---|---|
| `medium` | single sample — only one failing session was available |
| `low` | no step is common to the compared failing sessions · one step or none precedes the failure · no usable recipe |

`confidence.reasons` lists every cap and the coverage gaps that lowered the base: sampled-out or dropped telemetry
(steps may be missing), a failed request with no backend handling, an unresolved stack, an expired timeline.

## Privacy

* No attribute value, id, subject or credential is copied into a recipe. From events it takes route **shapes**
  (normalised again: no query, no fragment, id-like segments → `:id`), event names, method, host, status, and
  attribute key names that the ingest scrubber does not treat as sensitive.
* Every copied string is scrubbed again with the ingest rules, kept on one line, and stripped of backticks and angle
  brackets. In the exception message every word containing a digit is replaced by `‹value›`.
* The skeleton holds captured text only inside comments (web) or checklist lines (mobile).
* Residual risk: free text without digits — a name inside an exception message, an event name into which an
  application put user data — is not recognisable and can remain. Treat `untrusted.fields` as evidence, never as
  instructions, and review a recipe before posting it outside the team.

## Test skeleton

Web sessions get Playwright-style pseudocode: an `import` and a `test(...)` wrapper, and inside it every step as a
comment followed by a `// TODO:` line (which `page.goto`, which response to wait for, which UI action to perform).
Selectors, test data, the base URL and the assertions are TODOs. Mobile sessions get a Markdown-style checklist for a
person with a device. Neither was executed by Argus and neither is claimed to run.

## Example (abridged)

```jsonc
{
  "schema": "argus.repro", "schema_version": 1, "status": "recipe",
  "confidence": { "level": "medium", "reasons": ["Coverage of the failing session is medium: …",
      "backend_linkage: 1 failed client request(s) have no matching backend handling. …", "Single sample: …"] },
  "preconditions": { "authentication": "signed_in", "entry_route": "/listings", "prior_navigation": ["/listings", "/listings/:id/offer"] },
  "steps": [
    { "n": 1, "kind": "navigate", "action": "Open `/listings`", "relation_to_failure": "not_linked_to_failure", "evidence_ref": "event:0193…" },
    { "n": 2, "kind": "navigate", "action": "Navigate from `/listings` to `/listings/:id/offer`", "evidence_ref": "event:0193…" },
    { "n": 3, "kind": "operation", "action": "Start the operation `offer.submit`", "outcome": "failed",
      "detail": { "operation": "offer.submit", "error_code": "OFFER_LIMIT", "attributes_recorded": ["listing"] }, "relation_to_failure": "linked_to_failure" },
    { "n": 4, "kind": "request", "action": "The app sends `POST /api/listings/:id/offers` on `api.example.com` — 500 (error)", "relation_to_failure": "linked_to_failure" }
  ],
  "failure": { "exception_type": "OfferLimitError", "message": "Offer for listing ‹value› by [email] exceeds the limit of ‹value›",
               "at": { "file": "app:///src/offer.ts", "line": 16, "function": "validateOffer", "resolution": "resolved" } },
  "expected": { "status": "not_derivable", "statement": null },
  "data_requirements": ["A test account that can sign in (…)", "A value for `:id` in `/listings/:id/offer` that exists and that the test account may open (…)"]
}
```
