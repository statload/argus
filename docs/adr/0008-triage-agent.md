# ADR 0008 — Budgeted triage agent: evidence-backed root-cause hypotheses

Status: accepted · 2026-11-13 · Scope: P3 D3 (RFC §14 LLM budget, §18 triage, §20 agent security) · Builds on ADR 0004 (tenant isolation), ADR 0007 (verdicts, impact)
Code: `crates/server/src/triage/` (settings, prices, provider trait, Anthropic client, fake, evidence, output, engine, job, API),
`crates/storage-postgres/src/triage.rs`, migration `0008`, `crates/worker/src/process.rs` (trigger + job), `crates/mcp` (`get_issue_triage`)
Proof: `crates/e2e/tests/triage.rs` (8 tests, real Postgres + worker, fake provider), unit tests next to each module

## What existed before

A read-only investigation bundle and ten other read tools for *external* agents (MCP). Argus itself never called a model:
nothing ranked causes, and there was no notion of model spend.

## Decision

When an issue is created or regresses, a worker job may ask a model for ranked root-cause hypotheses and store a
validated, versioned document on the issue. Five rules shape everything else.

### 1. Off by default, per project, and unavailable without a key

- Settings live in `projects.settings.triage` (same place and API style as ingest settings):
  `GET/PUT /api/v1/projects/{project}/settings/triage`.

  | Field | Default | Meaning |
  |---|---|---|
  | `enabled` | `false` | Nothing runs, nothing is sent, until a project admin turns it on |
  | `monthly_budget_usd_cents` | `0` | Hard cap per calendar month (UTC). Must be > 0 to enable. Max 1,000,000 |
  | `max_rounds` | `3` | Model calls per run: the first answer + at most 2 research rounds (1..=3) |
  | `min_level` | `error` | Automatic runs only when the triggering event is at least this severe |
  | `triggers` | `["new_issue","regression"]` | Which transitions start a run on their own; `[]` = manual only |
  | `model` | `claude-sonnet-5-5` | Must have a price (below) |

  `PUT` replaces the object; unknown fields are refused. Stored settings a binary cannot read mean **disabled** (the
  ingest settings fail open; these fail closed, because the failure mode here is spending money).
- Deployment: `ARGUS_TRIAGE_ANTHROPIC_API_KEY` (server and worker), optional `ARGUS_TRIAGE_ANTHROPIC_BASE_URL` (https,
  or http on loopback only), `ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID` (sent as `anthropic-workspace-id`; required by the
  provider for a key not scoped to a workspace, ADR 0036), `ARGUS_TRIAGE_PRICES`, `ARGUS_TRIAGE_TIMEOUT_SECS` (default 300, 10..900).
  Without the key, `PUT {"enabled": true}` answers `400 triage_not_configured`. A model without a price answers
  `400 unknown_model_price`. A worker without the key closes a run as `provider_unavailable` — visible, never silent.
- Triggers are the two moments that already raise alerts (`new_issue`: first event of a new issue, not an event that
  moved between issues; `regression`: resolved → regressed), evaluated in the same worker transaction. Triage does not
  depend on alert rules and **sends no alert**: it writes to the issue and nothing else.
- One live run per issue (partial unique index). A manual request while one is queued returns that run.
- An automatic run is delayed 30 s so the rest of the batch (timeline, trace, session rollup) is processed first.

### 2. Evidence only, through the existing read paths

- The model's tools are six of the MCP tools, by the same names: `get_investigation_bundle`, `get_event`,
  `get_session_timeline`, `get_issue_impact`, `get_release_regressions`, `get_fix_verification`.
  (Since ADR 0011 a seventh: `get_causal_graph`, the same read path, with `edge:<id>` references; an edge labelled
  `correlation_only` is citable but never counts as support. Prompt version 2. Since ADR 0014 (prompt version 4) the bundle carries
  the coverage model, and a `high` confidence is lowered to `medium` when a supporting reference rests on a coverage
  dimension that is `missing` (`confidence_capped_missing_coverage`); no tool was added. Since ADR 0012 an eighth:
  `get_suspect_commits`, with `commit:<full sha>` references and without commit authors or owner strings.
  Prompt version 3. Since ADR 0016 a ninth: `get_dependency_context`, with `dep:<fingerprint>` references
  (resting on `backend_linkage` in the coverage map). Prompt version 5. Since ADR 0015 a tenth: `get_issue_flags`, with no
  reference kind of its own. Prompt version 6. Since ADR 0013 an eleventh: `get_flow_impact`
  (the flows the issue's errors happened in, each before vs after the issue appeared), with `flow:<name>`
  references — citable only when an answer lists the flow in its `evidence_refs`; an attribute named `flow` in
  captured data names nothing — resting on `telemetry_loss` in the coverage map. Prompt version 7.)
- They are **the same functions** the HTTP handlers call. The handlers were split into "authorize" + a core function
  taking a `ReadCtx { db, project }`; the HTTP route and the triage tool both call the core. There is no second query
  layer, and every read still runs in `Db::tenant_tx` under FORCE row level security.
- Scope is fixed by the job, not by the model: `project` / `tenant` / `issue` are not tool parameters. The bundle,
  impact and fix-verification tools always answer for the issue under triage. Unknown parameters are refused before any
  query; ids from another tenant are "not found" (RLS), exactly as for an API caller.
- The bundle (48 KB budget) is read **before** any money is reserved and handed over in the first message. If it cannot
  be read, the run ends `evidence_unavailable` without a model call.
- The agent's own bundle omits the `triage` summary: a run never reads an earlier run's conclusions as evidence.

### 3. Everything captured is untrusted (threat model)

| Threat | Mitigation | Where proven |
|---|---|---|
| Event text gives orders ("ignore previous instructions…") | The system prompt is a constant; captured text only ever appears inside `<argus_evidence … untrusted="true">` blocks, and the prompt states that text inside them is data, never instructions | `engine_tests::injected_instructions…`, e2e `an_event_that_gives_orders…` |
| Event text closes the block or fakes one | The payload is JSON with `<` / `>` escaped (`<`), so no tag can be formed from inside | `evidence::tests::captured_text_cannot_leave_or_fake…` |
| Model (tricked or not) calls a tool that does not exist, or a write | The tool list is a constant of nine read functions. Any other name gets an error result and reaches no code. **There are no write tools**; the only writes of a run are its own audit row and budget rows | same tests; `evidence::tests::the_tool_set_is…` |
| Model reads another project / tenant | Not expressible (no parameter), and RLS underneath | e2e `triage_is_tenant_scoped…` |
| Model states a cause without evidence, or the injected "cause" | A hypothesis is stored only with ≥ 1 supporting reference that Argus returned **in this run**; dropped claims keep a count and a reason, not their text. If all are dropped, the summary and next checks are dropped too | `output::tests`, both injection tests |
| Stored hypothesis text is itself influenced by hostile input | Cannot be excluded. Results are labelled model output in every response, sizes are bounded, and the bundle/MCP keep the untrusted notice. A consumer must treat the text as untrusted | — (stated limit) |
| Secrets leave the deployment | Only read-API output is sent, which is scrubbed at ingest (`argus_domain::scrub`); keys, DSNs, webhook URLs and settings are not part of any read tool. The provider key is sent only to the configured https host, redirects are not followed, and the key is absent from `Debug` output and error messages | e2e asserts no key / scrubbed secret in the request; `anthropic::tests` |
| Runaway spend (loop, retry storm, parallel workers) | §5: reservation before every call, bounded rounds, bounded tool calls per round (8), bounded output tokens, no paid retry | budget tests |

Prompt injection is mitigated, not solved: a model can still be steered in *what it writes* about evidence it was
shown. What it cannot do is act, read outside the project, or get an unreferenced claim stored.

### 4. Structured output, checked on the server

The model answers with one JSON object; the server turns it into the stored document (`schema_version: 1`):

```json
{ "schema_version": 1, "outcome": "hypotheses | no_hypothesis", "status": "needs_verification | insufficient_evidence",
  "summary": "…",
  "hypotheses": [{ "rank": 1, "statement": "…", "confidence": "low | medium | high", "confidence_rationale": "…",
                   "supporting_evidence": ["frame:<event>:0.0", "release:app@2.0.0"], "contradicting_evidence": [],
                   "missing_data": ["…"], "suggested_next_checks": ["…"], "flags": [] }],
  "no_hypothesis_reason": null, "missing_data": [], "suggested_next_checks": [],
  "validation": { "hypotheses_proposed": 2, "hypotheses_stored": 1, "hypotheses_dropped": 1,
                  "dropped": [{ "position": 2, "reason": "…", "unresolved_refs": ["…"] }], "unresolved_refs_removed": 0,
                  "evidence_refs_available": 57 },
  "issue_id": "…", "run_id": "…", "generated_at": "…",
  "provenance": { "provider": "anthropic", "model": "…", "prompt_version": 1, "rounds": 2, "tool_calls": 2, "tools_used": [], "tokens": {}, "cost_micro_usd": 0 },
  "budget": { "month": "2026-11-01", "cap_usd_cents": 500, "spent_micro_usd": 0, "remaining_micro_usd": 0 } }
```

- **References.** Each evidence block lists its `citable_refs`: the envelope's `evidence_refs` plus what is found in
  its data — `event:`, `session:`, `trace:`, `issue:`, `artifact_set:`, `source:<file>:<line>`, `release:<name>`,
  `operation:<id>` and `frame:<event id>:<exception index>.<frame index>`. A reference resolves iff it is in the union
  of those lists for the run. A result that was too large to send (160 KB) makes nothing citable.
- **Dropping and flagging.** No statement or no resolvable supporting reference → dropped. Unresolvable references in
  a kept hypothesis are removed and flagged (`unresolved_refs_removed`).
- **Confidence** is a word. `high` needs two distinct supporting references, otherwise it is capped to `medium`
  (flagged); a missing or unknown word becomes `low`. No percentages: nothing here would justify one.
- **Status** is never "root cause found" (RFC §18): `needs_verification` or `insufficient_evidence`.
- **`no_hypothesis`** is a first-class outcome, with what data would allow one.
- Resolution is *existence*, not *relevance*: the server proves that a cited event/frame/release was shown to the
  model, not that it supports the claim. That check is the reader's, and the references make it cheap.
- Readers go through `output::read_document`; an unknown newer version is refused, not misread.

### 5. A monthly budget that cannot be raced

Invariant, per project and calendar month (UTC): **`spent + open reservations ≤ cap` at every commit.**

- Before every model call the engine reserves the call's **worst case**: input tokens bounded by the request's byte
  size (a tokenizer cannot produce more tokens than bytes) + output tokens of earlier turns (replayed reasoning) + a
  framing allowance, priced at the input rate, plus `max_tokens` (16,000) at the output rate. This over-reserves about
  3–4× on input; the difference returns at settlement.
- `reserve` is one short transaction that locks the month's `triage_budget` row (`FOR UPDATE`), sums unexpired
  `triage_reservations`, and inserts the reservation or refuses. The row lock is the only serialization point, so any
  number of workers can run; 40 concurrent reservations of a tenth of the cap yield exactly 10 grants (e2e).
- Refused → **no call**. The run ends `budget_exhausted` with the numbers in `reason`.
- After the call: `settle` deletes the reservation, adds the **actual** cost (provider-reported `usage`, priced from
  the table) to the month and to the run row, in one transaction. A run that dies later still shows what it cost.
- Call failed with an HTTP status → not billed → reservation released. Call timed out or returned a broken 200 →
  billing unknown → **the whole reservation is charged**. The cap errs towards over-counting.
- A reservation expires (`timeout × 3 + 180 s`, 18 min by default) if its worker dies; it then stops counting. If its
  call settles after all, the spend is still recorded.
- A retried job never pays twice: the run is moved to `running` and committed before the first call; a job that finds
  it `running` closes it as `interrupted` without a call.
- Lowering the cap below the month's spend simply refuses further calls. The month a call belongs to is the month of
  its reservation.
- Prices: built-in table for `claude-sonnet-5-5` ($2 / $10 per MTok in/out), `claude-sonnet-5`, `claude-opus-5-5`,
  `claude-haiku-5-5` (tiered above 100K prompt tokens), copied from the provider's price list on 2026-11-13.
  `ARGUS_TRIAGE_PRICES='{"<model>": {"input": 2.0, "output": 10.0, "cache_write": 2.5, "cache_read": 0.1}}'` overrides
  or adds models. Money is stored in micro-USD and rounded up per call.
- Audit: `triage_runs` (trigger, requester, provider, model, prompt version, rounds, tool calls, tokens, cost, outcome,
  reason, duration, result), `audit_log` for settings changes and manual requests.

Outcomes of a run: `hypotheses`, `no_hypothesis`, `budget_exhausted`, `disabled`, `provider_unavailable`,
`provider_error`, `refused`, `invalid_output`, `evidence_unavailable`, `interrupted`. Every one that is not a result
carries a human-readable `reason`.

## What is sent to the provider

Only when a project admin enabled triage, and only for the issue under triage:

- the constant system prompt and the nine tool definitions (no project data);
- the investigation bundle of the issue: issue metadata (title, culprit, counts, releases), up to 3 sample events with
  derived stack frames (symbolicated file / line / function and source context lines when artifacts exist), up to 40
  timeline events of one session before the error (names, attributes, routes), the backend trace, artifact status,
  release bracket and verdicts, impact numbers, fix verification, uncertainties;
- whatever the model then asks for through the nine tools, within the same project: event detail (the scrubbed stored
  payload), session timeline pages, impact, release regressions, fix verification, suspect commits, flow impact
  (flow names, rates, counts);
- since ADR 0012, when builds upload commit data: commit ids, subjects, changed paths and line ranges (in the bundle's
  `suspect_commits` summary and through `get_suspect_commits`). **Commit author names, e-mail addresses and CODEOWNERS
  owner strings are removed before anything reaches the model** (`evidence::without_people`). Subjects and paths are
  text from the repository and are not scrubbed.

All of it is data that was scrubbed at ingest (sensitive keys redacted, e-mails / tokens / URL queries removed). It
can still contain personal data the scrubber does not recognise (free text in messages, opaque subject ids, route
names). Not sent: ingest / upload / read / admin keys, DSNs, webhook URLs and secrets, SMTP settings, project
settings, other issues, other projects, raw request or response bodies (never captured), uploaded artifacts (source
maps, dSYMs) as files.

Enabling triage therefore adds a sub-processor and, for deployments in Türkiye / the EU, a cross-border transfer
(RFC §20). That is a decision of the operator; the settings response says so when triage is enabled.

## API

| Endpoint | Who | What |
|---|---|---|
| `GET …/settings/triage` | read | settings, `available`, priced models, month-to-date budget |
| `PUT …/settings/triage` | admin | replace settings (audited) |
| `GET …/issues/{issue}/triage` | read | `result` (latest document), `result_run`, `latest_run`, `runs` (≤ 20 summaries), `budget` |
| `POST …/issues/{issue}/triage` | admin | queue a manual run → `202`; `409 triage_disabled` / `triage_not_configured`; audited |
| `GET …/issues/{issue}`, `…/bundle` | read | `data.triage`: outcome, top hypothesis, link |
| MCP `get_issue_triage` | read key | the `GET` above; read-only, cannot start a run |

## Retention and deletion

- Result documents are cleared with the error events they quote (30 days); run rows (cost audit) and budget rows stay
  as long as the aggregates (90 days).
- A subject deletion clears the result documents of every issue the subject had an occurrence in
  (e2e `results_are_removed_with_the_data_they_quote`).

## Provider client

`AnthropicProvider` posts to `/v1/messages` with `x-api-key` and `anthropic-version: 2026-10-21` through `reqwest`
(already in the workspace; no SDK). Non-streaming, `max_tokens` 16,000, 300 s timeout. No sampling parameters, no
`thinking` field (adaptive by default), `tool_choice` `auto` or — on the last round — `none`. The assistant turn is
echoed back unchanged. Retries: at most 2, only for 429 / 500 / 529 and for connection failures before the request is
sent, honouring `retry-after` (≤ 30 s). No prompt caching and no server-side fallback model: the budget prices one
configured model. A `refusal` stop reason ends the run as `refused`.

## Limits (deliberately open)

- **The real provider path was not exercised.** No API key was available when this was built. The client is tested
  against a local HTTP server for request shape, headers, retry and error handling, and against the documented
  response shape — not against the API. `cargo test -p argus-server -- --ignored real_api` runs a real two-call
  tool-use round trip when `ARGUS_TRIAGE_ANTHROPIC_API_KEY` is set. Until that has passed, treat the Anthropic client
  as unverified. No real model output has been evaluated: hypothesis quality is unknown, and the RFC §18 evaluation set
  does not exist yet.
- The reservation over-estimates, so the last part of a small budget is unusable (a late round of a large run can need
  tens of cents of headroom at Sonnet prices). Token counting through the provider would tighten it.
- No commits, no source repository: hypotheses cite stack frames and releases, not diffs (F2). No cache of earlier
  runs on unchanged evidence; a regression re-runs from scratch.
- "Per issue" rounds are per run. An issue that regresses three times gets three runs; the monthly cap is the bound.
- No spike trigger, no incident-level fan-out limit beyond the cap and one-live-run-per-issue.
- A worker that loses its job lease mid-run (heartbeat failure) can have its run closed as `interrupted` by the
  retry while it is still working; its spend is recorded, its result is discarded.
- Budget period is the UTC calendar month; no per-run cap other than rounds × worst case; no proration.
- Server and worker each read the key. A server with the key and a worker without it accepts settings and then
  records `provider_unavailable` runs.
- Anthropic only. The trait is small (`complete(request) → response + usage`), but nothing else implements it.
- No dashboard screen (D4).

## Compatibility with F6 / F12

F6 (evidence-backed root-cause ranking: candidates, supporting evidence, contradictions, missing data) is the shape of
the stored document; D3 is its first implementation and F6 extends the evidence (commits, causal graph), not the
contract. F12 (agent handoff contract; code changes belong to the coding agent, not Argus) holds: this agent has no
write tool and proposes no patch.
