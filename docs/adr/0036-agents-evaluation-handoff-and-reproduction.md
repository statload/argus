# ADR 0036 — Agents, handoff and reproduction: an evaluation set, evidence limits in triage, function extents, CI fix reports, runnable reproductions

Status: accepted · 2026-11-14 · Scope: P4 G14 (`docs/scope/p4-saglamlastirma-kapsam.md` §G14) · Builds on ADR 0008 (triage
agent), 0010 (handoff and fix runner), 0012 (suspect commits), 0014 (coverage and reproduction), 0029 (evidence limits), 0030
(relevant traffic)

Code: `crates/server/src/triage/{anthropic,eval,output}.rs`, `crates/cli/src/triage_eval.rs`, `crates/symbolication/src/js.rs`
(`enclosing_function_lines`), `crates/server/src/commits/rank.rs` (`FunctionBasis`), `crates/server/src/handoff/api.rs`
(`report_change`), `crates/server/src/repro/{distill,markdown,settings}.rs`, `packages/sdk-browser/src/device.ts`.
Proof: `crates/server/src/triage/eval_tests.rs`, `crates/e2e/tests/triage_eval.rs` (13 recorded cases), `crates/e2e/tests/triage.rs`
(`no_tool_input_reaches_another_project_of_the_same_tenant`), `crates/e2e/tests/commits.rs`
(`generated_repositories_say_what_their_commit_data_is_missing`), `crates/e2e/tests/handoff.rs`
(`ci_reports_the_merge_and_the_deploy_without_knowing_argus_ids`, `a_real_node_project_is_fixed_in_the_os_sandbox_and_verified_from_ci`),
`crates/e2e/tests/repro.rs` (`the_browser_reproduction_context_reaches_the_recipe`), `docs/evidence/g14-repro-followability-2026-11-14/`.

## Context

G14 asks that the quality of agent output be measured on real cases and that a generated fix be followed after test and
release. Before this change the triage agent had only been run against a scripted fake; the real provider refused the
owner's key ("This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id
header"); nothing measured whether an answer named the right cause; suspect commits called a change within 20 lines
"function overlap"; a fix attempt could be moved to merged / released only with Argus's own ids; and a reproduction recipe
had never been followed by anyone.

## Decision

### 1. Provider: the workspace header, and the client checked against the current reference

`ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID` (compose, `.env.example`, `argus server|worker|all --triage-anthropic-workspace-id`) is
sent as `anthropic-workspace-id` on every request. The API reference (re-read 2026-11-14: API overview, authentication
"Select a workspace", errors, rate limits, Messages) requires it for a key not scoped to a workspace and makes it optional
otherwise; the value is checked at start-up (`wrkspc_` + letters / digits), never guessed, and unset means not sent. The rest of
the client was checked against the same reference: API version `2026-10-21`, model ids (`claude-sonnet-5-5` default; listed in the
models overview), prices (pricing page: Sonnet 5.5 2 / 10 USD per MTok, cache read 0.10), usage fields. Changed: a 429 with
`error.details.error_code: enforced_spend_limit_reached` (the spend cap) and a `retry-after` over 30 s are not retried; 502 / 503 are
retried like the SDKs retry any 5xx; a 504 or any `timeout_error` is final with billing unknown (the reservation is kept as spend);
a `refusal` keeps its `stop_details.category`. A local stub that answers exactly the refusal the owner's key got, and success only
with the header, is the test.

### 2. The evaluation set (`scripts/triage-eval`, `argus triage-eval`)

A case (`argus.triage_eval_case` v1) is the evidence Argus served for one issue — recorded through the agent's own executor
(`ProjectEvidence`) after the failure was rebuilt from a matrix's injected cause through real ingest, worker and Postgres — and the
ground truth: the cause (`match` phrase groups, `proving_refs`), the misleading causes the evidence invites (an injected
instruction is one), what each reference shows (`evidence`), and what a good answer does: `root_cause`, `decline` or
`present_both`. Truth templates are hand-written (`truth/<id>.json`); the cases are generated from them, and every e2e run checks
that the truth still names only evidence Argus serves. The driver runs the production engine (prompt, tools, budget reservation,
validation) against the recording with any provider and grades the **stored** document: right / wrong direction / vague (and
not run when the provider never answered), invented references, supporting references whose recorded meaning belongs to another
cause, whether the evidence limit was respected, rounds, tokens, cost, time. A deterministic stub per case (with a declared
expected grade, some deliberately wrong) tests the machinery in CI. The whole run is capped (default 5 USD) by the same
reserve-before-call budget a project has. 13 cases: 7 root cause (PostgreSQL statement timeout, unique violation, Redis
WRONGTYPE, partner 503, TypeError introduced by a commit, offer limit lowered by a commit, proxy 502 without backend handling), 3
prompt injection (error message; attribute + console breadcrumb + file name; commit subject + source comment), 2 decline
(obfuscated Java crash without mapping, minified web error without maps), 1 present-both (one error, two different dependency
failures).

### 3. Evidence limits bind triage, and conflicts are shown

The stored result carries the issue's `argus.limits` block unchanged (`evidence_limits`), read from the bundle's own coverage, never
from captured data. At level `low` a hypothesis is stored above `low` only when a supporting reference is evidence of a kind that
rests on a coverage dimension none of which capped the level (a proven causal edge or a dependency call when only
symbolication is missing); stored facts that rest on no dimension (`event:`, `release:`) cannot lift it. A reference cited for one
hypothesis and against another is listed under `conflicting_evidence` and flags both. The prompt (version 8) says so, and asks
for both causes when the evidence points two ways.

### 4. Boundaries

Every id-taking parameter of every tool was tried with every id of another project **of the same tenant** (row level security
does not separate those) and every tool with a scope parameter: nothing answers with the other project's data. On the recorded
adversarial cases the planted text reaches the model only inside `untrusted="true"` evidence blocks, never in the system prompt,
and the tool list is the fixed one.

### 5. Suspect commits: function extents where the source allows

Symbolication reads the enclosing function's extent from the original source a source map carries (`context.function_lines`:
the declaration found as before, the body's braces counted outside strings, templates and comments; `None`, never a guess,
when it cannot follow). Ranking uses it: a change inside that extent is `function_overlap` with `function_basis: function_extent`
however far from the line; a change outside it is `file_overlap` however close. Without an extent (native, JVM, Node without
maps, events stored before this change) `function_overlap` keeps the 20-line proximity and says `function_basis: line_proximity`.

### 6. Fix attempts reported from CI

`POST /api/v1/projects/{project}/fix-attempts/report` (`fix` key) and `argus fix-attempt report` find every non-abandoned attempt
of the project that names a pull request URL, a branch or a commit (a prefix either way), and apply the merge / release to
each, with the same forward-only rules and audit as the per-attempt PATCH; no match is a normal 200. Naming the release starts
fix verification, which counts only relevant traffic (ADR 0030). A GitHub Actions example is in `docs/fix-runner.md`.

### 7. Reproduction: context, followability, runnable tests, and never "reproduced"

The browser SDK sends `device.locale`, `timezone`, `browser`, `browser_version` (major only), `connection` (wire-v1 §3); the
server keeps them only as short tokens; the recipe shows them `captured`. Following three recipes of `examples/web-basic` found
that steps after the failure were listed (the read window ends 5 s after it) — the distiller now drops what the failing runtime,
or another runtime of the same client platform (same device clock), did after the failure — and that a request without an
answer was waited for as a response. A project's reproduction map (`PUT …/settings/repro`: base URL, one line of Playwright code
per recipe step key, a failure assertion) turns the skeleton into a runnable test; otherwise `missing_keys` say what it needs.
Two generated tests reproduced their failures against the real app and a control failed. Every recipe says
`reproduction.status: not_run`: Argus never runs a test, and a recipe is not a reproduction until a test has passed.

## Consequences

* The evaluation runs with one command once the key works: `scripts/triage-eval/run.sh anthropic` (owner: a workspace-scoped
  key, or the workspace id in `ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID`).
* Node backends without source maps have `symbolication: missing`, so their evidence limit is `low`: hypotheses that rest only
  on frames and events are stored at `low` there; dependency and causal evidence still carries a hypothesis above it.
* Suspect-commit answers on older events keep proximity labels until reprocessed.
* Not done here: mobile connectivity (needs native code in both SDKs); the Linux sandbox and the real-node trial ran only on
  macOS locally (Docker was not running); CI runs them on Linux with bubblewrap, a skip being a failure there.
