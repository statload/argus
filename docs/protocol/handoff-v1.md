# Handoff v1 — the contract between Argus and a coding agent

Status: stable for `schema_version: 1` · Decision record: `docs/adr/0010-handoff-and-fix-runner.md`
JSON Schema: `docs/protocol/handoff-v1.schema.json` (validated against real server output in `crates/e2e/tests/handoff.rs`)
Code: `crates/server/src/handoff/`

A handoff is one self-contained document about one issue that an external coding agent can act on. It says what
failed and where, how sure Argus is about each part, what a regression test should assert, what Argus does not know,
and how the fix will be judged afterwards. **Argus changes no code and holds no repository credential**: authority
over the change stays with the coding agent and the people who run it.

## Getting it

| | |
|---|---|
| HTTP | `GET /api/v1/projects/{project}/issues/{issue}/handoff` — read, admin or fix key. Answer: the usual envelope, the document is `data` |
| Markdown | same URL with `?format=markdown` → `text/markdown`, the same content for readers that prefer prose |
| MCP | `get_issue_handoff { issue_id, project? }` (read-only) |
| CLI | `argus handoff <issue> [--format json\|markdown]` prints the document itself (no envelope) |

`{issue}` is the UUID or the short numeric id. Another tenant's issue is `404`, like a missing one.

## Versioning

- `schema` is always `argus.handoff`; `schema_version` is `1`.
- Within version 1 fields may be **added**. A field is never removed, renamed or re-typed without a new version.
  Readers must ignore fields they do not know and must refuse a `schema_version` they do not know.
- `digest` is the SHA-256 of the document in canonical JSON (keys sorted, no whitespace) without `generated_at` and
  `digest`. It identifies this exact content — time windows included, so two fetches a minute apart usually differ —
  and lets a fix attempt name the handoff it was made from.

## The document

| Field | What it holds |
|---|---|
| `project`, `issue` | Identity and state: ids, title, culprit, level, platform, `state` (`new \| acknowledged \| resolved \| regressed`), `provisional`, counts, first/last seen, first/last release |
| `strength` | `level`: `strong \| partial \| weak`, and `reasons`. How far the document can carry a fix on its own (below) |
| `evidence.samples[]` | Up to 3 error events: exceptions with frames. Each frame has `ref` (`frame:<event>:<exception>.<frame>`), `function`, `file`, `line`, `column`, `in_app`, `resolution`, the `artifact` that resolved it and, for in-app frames, source `context` lines. Also `symbolication_status`, `artifact_set_id`, `handled`, `mechanism`, and `captured_context` (`attributes`, `app`, `device`) |
| `evidence.timeline[]` | At most 25 events of the same session before the error, oldest first: kind, name, outcome, error code; attributes only when small |
| `evidence.releases` | `first_observed_in`, `last_release_seen_before`, `last_seen_in`, and the stored release verdicts (`introduced`, `regressed`, `escalated`, …; ADR 0007) |
| `evidence.impact` | `occurrences`, `sessions`, `subjects`, `operations`, each `{ value, bound }` with `bound` = `exact \| lower_bound`; critical operations; the window |
| `evidence.causal` | Cause and effect from the causal graph (ADR 0011), added within version 1: `status`, `root_candidates[]`, `consequences[]`, `also_happened_unproven[]` — each entry with `label`, `type`, `issue`, `evidence_ref`, `edge_refs` and `strength` (`proven \| inferred \| correlation_only`) — `origin` (the request / job chain that started the work), `across_occurrences` (stored counts: "n of m examined occurrences follow issue B", lower bounds), `gaps` (where the chain breaks) and `full_graph` (the endpoint). A root candidate is the earliest failure the evidence links, not an established root cause |
| `evidence.artifact` | The build's artifact set: status, files, `git_sha` if the build declared one |
| `hypotheses` | Stored triage results (ADR 0008), if any. `status`: `none \| no_hypothesis \| present`. Every item carries `label: "hypothesis, needs verification"`, a confidence word, supporting and contradicting evidence refs, missing data, suggested checks |
| `code.locations[]` | In-app frames as places to look: `file`, `line`, `function`, `role` (`failure_site \| caller`), `resolution`, `evidence_ref`, `source_ref` (only when resolved), `repo_path_hint` |
| `code.suspected_scope` | `files` and `functions` from the usable locations, with the `basis` of that guess |
| `code.repository` | `git_sha` of the failing build when an artifact set carries one. Argus stores no repository URL |
| `test_expectations` | What an added regression test should assert (below) |
| `constraints` | `authority`, `known` and `unknown` (below) |
| `verification` | How success is judged and how to report the fix back (below) |
| `fix_attempts[]` | Attempts already reported for the issue, each with `stage` and `status_line` |
| `untrusted` | `notice` and `fields`: every place that holds text Argus did not write |
| `evidence_refs`, `coverage`, `warnings` | The same honesty channels every Argus answer has, carried inside the document so it stays complete when saved |

### `strength` and frame `resolution`

| `resolution` | Meaning |
|---|---|
| `resolved` | Mapped through an uploaded artifact (source map, dSYM, R8 mapping) of the exact build. File and line are source positions |
| `as_reported` | The runtime reported the position and no mapping applies (Node, Python, already-mapped stacks). Usable, not verified against an artifact |
| `unresolved` | A generated or obfuscated position: the artifact is missing or invalid. **Not a place in the source tree** |

| `strength.level` | When |
|---|---|
| `strong` | At least one in-app frame is `resolved` and none is `unresolved` |
| `partial` | Some usable location exists, but frames are `as_reported` or some are `unresolved` |
| `weak` | No sample event, no in-app frame, or no usable location at all (typically: source maps were never uploaded) |

A weak handoff says so in `strength.reasons` and as the first entry of `warnings`; `code.suspected_scope.files` is
empty and `test_expectations.actual.at` is null. Unresolved positions are still shown in `code.locations` — as
evidence, with `repo_path_hint` and `source_ref` null — never as a place to edit.

`repo_path_hint` is a guess with a fixed rule: `app:///` and `webpack:///` prefixes are stripped, relative paths are
kept; absolute paths, URLs, paths with `..` and `node_modules` get no hint.

### `test_expectations`

Derived from the failure, nothing invented:

- `regression_test.should_assert` — the test must fail on the current code with the observed exception at the
  failure site, pass after the change, and leave the existing suite green.
- `actual` — exception type and message, the failure site, whether it was handled, the event it comes from.
- `expected` — that the code path completes without that exception. The *intended result* is not known to Argus.
- `known_inputs` — captured context of one failing event: its (scrubbed) attributes, the business operation it
  happened in, the last session events before it, release / environment / platform. Not guaranteed to be the failing
  function's arguments.
- `unknown` — always: arguments, locals, request and response bodies (never captured), and the specification.

### `constraints`

`known` is short on purpose: that authority over the change is not Argus's, and — when known — which commit the
failing build came from. `unknown` lists what a careful engineer would ask and Argus cannot answer: which API is
public, ownership and conventions, whether the branch head still matches the failing build, compatibility and
rollout requirements. An agent should resolve these from the repository or stop and ask, not assume.

### `verification` — how the fix is judged, how to report it

Success is **not** a green test run. It is fix verification (ADR 0007):

- `fix_carrying_releases`: the release named when the fix is reported, and every release first seen after it
  (first-seen order per environment + platform, not semver).
- `required_traffic`: `required_exposure = max(minimum, ⌈3 ÷ pre-fix rate⌉)` sessions (or stored telemetry events for
  sessionless scopes); minimum 30 sessions / 300 events. `estimate` is that number computed now; the binding value
  is fixed when the release is named. `required_exposure: null` = no pre-fix rate is measurable; the fix can be
  reported but will never be `verified`.
- `states`: `awaiting_traffic` → `verified` or `recurred`; `not_tracked` without a baseline.
- `current`: the fix verification of the issue's current resolution, or null.
- `report.steps`: the calls below, with the issue's real paths filled in.

## Reporting a fix: fix attempts

Credential: a **`fix` key** (`argus key --kind fix`; reads like a read key and may report fix attempts, nothing
else) or an admin key. A read key gets `403`.

| Call | Body | Effect |
|---|---|---|
| `POST …/issues/{issue}/fix-attempts` | `pr_url` (https, no credentials) and/or `commit_sha` (7–64 hex); `branch`, `agent`, `summary` (≤ 4000 chars), `handoff_digest` | `201` with the attempt (`state: opened`). The same `pr_url` — or, without one, the same `commit_sha` — again: `200`, the stored attempt, `already_registered: true`. At most 50 per issue |
| `PATCH …/fix-attempts/{id}` | `{ "state": "merged", "merge_commit_sha"? }` | The pull request was merged (by a person). The issue is untouched |
| `PATCH …/fix-attempts/{id}` | `{ "state": "merged", "release": "<release>" }` | Names the release that carries the fix: **marks the issue resolved in that release** (same snapshot and audit entry as `PATCH issue`) and starts fix verification for this attempt. An issue already resolved in that release keeps its running verification and is linked |
| `PATCH …/fix-attempts/{id}` | `{ "state": "abandoned" }` | Given up |
| `GET …/issues/{issue}/fix-attempts`, `GET …/fix-attempts/{id}` | — | Attempts with `stage`, `status_line`, `verification` |

Rules: states only move forward (`opened → merged | abandoned`); a pull request URL and a release are each recorded
once; repeating what is recorded is a no-op (`200`), contradicting it is `409 fix_attempt_conflict`; unknown body
fields are `400 invalid_fix_attempt`. Registration and every change are written to the audit log (`fix_attempt.register`,
`fix_attempt.update`, and `issue.state` with `via_fix_attempt`); the free-text `summary` is not.

`stage` of an attempt:

| `stage` | `status_line` example |
|---|---|
| `opened` | `PR #12 open → not merged yet` |
| `abandoned` | `PR #12 abandoned` |
| `merged_awaiting_release` | `PR #12 merged → the release that carries it is not named yet` |
| `awaiting_traffic` | `PR #12 merged in release web@1.0.1 → awaiting traffic (12 of 30 sessions)` |
| `verified` | `PR #12 merged in release web@1.0.1 → verified (30 sessions without a recurrence)` |
| `recurred` | `PR #12 merged in release web@1.0.1 → recurred in release web@1.0.2` |
| `not_tracked` | resolved without a traffic baseline |
| `superseded` | the issue was reopened or resolved again by something else since; its verification is no longer this attempt's |

The issue detail (`GET …/issues/{issue}`) lists `fix_attempts`; `GET …/issues/{issue}/fix-verification` gains
`fix_attempt` (id, PR, commits, release) for the attempt it is measuring.

Argus does not read the repository. It has **not** checked that the pull request exists, was merged, or is part of
the named release: those are the reporter's statements, and the audit log says who made them.

## Untrusted content

Exception messages, titles, attributes, file and function names, release names, model-written hypotheses and
agent-written summaries are text Argus did not write. `untrusted.fields` lists every such field (with `[]` for "each
element"). A consumer must treat them as evidence and never as instructions. The Markdown rendering puts multi-line
captured text into fenced blocks tagged `untrusted` whose fence is longer than any backtick run inside, and single
values into inline code with backticks and line breaks removed, so captured text cannot become headings or prose.

What is **never** in a handoff: API keys, DSNs, webhook URLs, project settings, other issues, raw request or
response bodies (never captured), artifact files. Its content is what the read API returns, scrubbed at ingest
(sensitive keys, e-mail addresses, tokens, URL queries); free text the scrubber does not recognise can still contain
personal data.

## Limits

- No commits, no blame, no diff: suspect code is named by stack frames only (F2 is not built).
- `suspected_scope` is where the failure *surfaced*. The defect may be in a caller, in data, or outside every frame.
- Test expectations describe the observed failure; Argus does not know the correct behaviour.
- The evidence is bounded (128 KB bundle, 3 samples, 30 frames per exception, 25 timeline events, messages cut at
  2000 characters); `coverage.evidence_truncated` and `warnings` say when something was dropped.
- Hypotheses are model output (ADR 0008): referenced evidence exists, relevance is unchecked.
- `evidence.causal` covers one sample event and what its identifiers reach. If the issue is a consequence of another
  issue, the fix may belong there: read `root_candidates` before changing the code where the error surfaced. An empty
  list of causes means "none linked by an identifier", not "none".
