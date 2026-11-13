# ADR 0010 — Agent handoff contract and the fix runner

Status: accepted · 2026-11-13 · Scope: P3 F12 (handoff and verification contract), F3 (PR → release → verification link), P4 E2 (fix runner) · RFC §18, §20
Builds on ADR 0004 (tenant isolation), ADR 0007 (fix verification), ADR 0008 (triage, untrusted evidence)
Code: `crates/server/src/handoff/`, `crates/storage-postgres/src/fix_attempts.rs`, migration `0010`, `crates/fix-runner/`, `crates/mcp` (`get_issue_handoff`), `crates/cli` (`handoff`, `fix-attempt`)
Contract: `docs/protocol/handoff-v1.md` + `handoff-v1.schema.json` · Operation: `docs/fix-runner.md`
Proof: `crates/e2e/tests/handoff.rs`, `crates/fix-runner/tests/runner.rs`, unit tests next to each module

## The conflict this resolves

E2 asks for a runner that applies an agent's patch, runs the tests and opens a pull request. F12 says code-change
authority stays with the coding agent, not with Argus. RFC §18 adds that a fix runner needs its own permissions and
an isolated checkout, and must not hold production or company-wide credentials.

If the Argus *server* ran the agent, it would have to hold repository write tokens for every customer, execute
customer code, and turn every ingested error message into input for a process with write access — a single
compromise would reach every repository.

## Decision

**The Argus server never holds repository credentials and never changes code.** There are two deliverables on two
sides of that line.

1. **Handoff (server, MCP, CLI).** A versioned document built only from what Argus knows, plus an API to record what
   is reported back (fix attempts) and tie it to fix verification.
2. **Fix runner (a separate program the user runs where the code lives).** It uses *their* checkout, *their* git
   remote, *their* `gh`, *their* agent subscription. Argus gives it a document and receives a report.

### Why a separate binary and not `argus fix-runner`

`argus-fix-runner` is its own crate and binary with **no dependency on any other Argus crate**; it talks to Argus
through the documented HTTP API only.

- Trust boundary in the artifact, not just in a flag: the binary that serves tenant data contains no code that
  drives git or starts agents, and the binary that sits next to a repository contains no server, no SQL, no
  symbolication parsers.
- It is installed on developer machines and CI runners. It should be small, and its dependency list (reqwest, clap,
  tokio, serde, toml) is what a security review of "the thing with access to our code" has to read.
- It can be released and pinned independently of the server; the contract between them is `handoff-v1` and four
  HTTP calls.

One new dependency: `toml` (`=1.2.1`, MIT OR Apache-2.0, parser only) for `argus-fix.toml`. Path globs, the JSON
Schema subset validator used in tests and process-group handling are written here rather than imported.

### Handoff

- `GET …/issues/{issue}/handoff` builds the document from the **investigation bundle** (the one evidence read path,
  under `Db::tenant_tx` and FORCE RLS), the stored triage result, the fix attempts and a read-only evaluation of the
  fix-verification baseline. `build` is a pure function over those inputs.
- Honesty is structural: every frame has a `resolution`; `strength` (`strong | partial | weak`) is computed from the
  frames, and a weak handoff offers **no** source location and says why. Impact numbers keep `exact | lower_bound`.
  Hypotheses are labelled `hypothesis, needs verification` at the list and on every item.
- Test expectations and constraints state what is **unknown** (arguments, specification, public API, ownership)
  instead of filling the gap.
- The verification contract is ADR 0007's, with the traffic estimate for this issue and the exact calls to report
  back.

### Fix attempts (migration 0010)

`fix_attempts`: `issue_id`, `state` (`opened | merged | abandoned`), `pr_url`, `pr_number`, `commit_sha`, `branch`,
`agent`, `summary`, `merge_commit_sha`, `release`, `tracked_resolved_at`, `handoff_digest`, actor and timestamps.
RLS as every tenant table; cascades with the issue and the project.

- **Idempotent registration**: unique on (issue, `pr_url`), or on (issue, `commit_sha`) without a PR; a retried
  report returns the stored row.
- **Forward-only**: `opened → merged | abandoned`; PR URL and release are write-once; a repeated change is a no-op,
  a contradicting one is `409`.
- **Link to verification without a second state machine**: naming the release calls the same `set_issue_state`
  as a manual resolve (baseline snapshot included) in one transaction and copies the issue's `resolved_at` into
  `tracked_resolved_at`. The attempt *is* the issue's current fix exactly while those two timestamps are equal;
  fix verification (computed at read time, as before) is then shown as the attempt's stage. A manual reopen or
  re-resolve changes `resolved_at`, and the attempt reads `superseded` — no row is rewritten.
- `fix-verification` answers gain `fix_attempt`; the issue detail gains `fix_attempts`.
- **A new key kind, `fix`** (`argus_fk_…`, project-scoped): everything a read key can do, plus fix-attempt writes.
  It cannot change issue state directly, delete subjects, or touch settings. A runner needs to write *one* thing to
  Argus; giving it an admin key would put deletion rights next to a process that reads attacker-influenced text.
- Audit: `fix_attempt.register`, `fix_attempt.update`, and `issue.state` with `via_fix_attempt`. The agent's free
  text stays out of the audit log.

### Fix runner

One run (`argus-fix-runner run --issue <id>`):

1. **Refuse early**: dirty working tree; unknown base; no sandbox when one is required; handoff of an unknown
   version; handoff weaker than `min_strength` (default `partial`); issue already resolved; an attempt already in
   progress; the branch already exists.
2. Create a **git worktree on a new branch** (`<prefix><short id>-<digest[..8]>`) in a temp directory outside the
   checkout. The user's checkout is never switched or modified.
3. Prove the sandbox on this machine (self-test: write inside succeeds, write outside fails, loopback connect fails).
4. Run the **agent command** inside the sandbox with a wall clock, an allow-listed environment and four
   `ARGUS_*` variables; read its structured result file.
5. Check **integrity** (main checkout, refs, git config and hooks, the worktree's `.git` link unchanged) and the
   **limits** (path allow-list, hard deny-list, max files, max lines, no symlinks, no submodules, no binaries).
6. Run the **test commands** inside the sandbox. All must pass.
7. Re-check integrity and that the staged tree is the one that was checked; **commit**.
8. Remove the worktree. Optionally **push** the branch and open a **draft** pull request through the user's `gh`.
9. **Register the fix attempt** in Argus with the fix key.

A run that does not reach step 7 leaves no worktree, no branch and no temp directory. After step 7 the branch is
kept even if publishing fails (exit code 7): finished work is not thrown away.

The agent interface is a command plus a result file, nothing agent-specific (`docs/fix-runner.md`). The shipped
adapter for a real agent is `argus-fix-runner adapter claude-code`, itself just such a command.

## Security

### Threat model

Event content — exception messages, attributes, file and function names, breadcrumbs — is written by whoever can
make an application report an error: in practice, any end user, and for a public DSN anybody. That text ends up in
a handoff that a **code-writing agent with write access to a checkout** reads. This is prompt injection into a tool
that can change code, and it must be assumed to succeed sometimes. A second input of the same kind is the repository
itself (the agent reads source comments), and a third is the model.

What an attacker wants: (a) code of their choosing merged into the product; (b) code executed on the runner's
machine or in CI with its secrets; (c) data out — source code, tokens, the Argus key; (d) damage to the repository
(force-push, deleted branches); (e) noise that burns money or reviewer attention.

### Mitigations

| # | Threat | Mitigation | Where proven |
|---|---|---|---|
| 1 | Injected text is taken as instructions | The handoff marks every captured field (`untrusted.fields`); Markdown puts captured text only in `untrusted` fences it cannot close and in sanitized inline code. The adapter's prompt is a constant that contains no captured text and tells the agent the handoff is data | `handoff::tests::captured_text_cannot_become_markup…`, e2e `missing_source_maps…`, `adapter::tests`; one real run in which the agent ignored an injected instruction (below) |
| 2 | The agent, steered or not, writes where it should not | Path **allow-list** (required, no default), a **hard deny-list** that configuration cannot lift (CI definitions, `.git`, `.gitmodules`, `.gitattributes`, hooks, `argus-fix.toml`), size limits, no symlinks / submodules / binaries. Checked on the staged change before tests run | `paths::tests`, `runner::a_change_outside_the_allow_list_is_aborted…` |
| 3 | Agent or tests write outside the worktree, or reach the network | **OS sandbox** (`sandbox-exec` on macOS, `bwrap` on Linux): writes only to the worktree, a private temp dir and the result dir; network denied unless configured per step. Verified by a self-test at the start of every run; without a working sandbox the runner refuses unless `mode = "none"` is written in the config | `runner::the_os_sandbox_stops_writes…` (macOS) |
| 4 | Agent tampers with git so that the runner's own (unsandboxed) git runs attacker code | Every runner git call disables hooks and external diff/textconv; git config, hooks, refs, HEAD and the worktree's `.git` link are compared before/after the agent **and** after the tests; any difference aborts | `runner::an_agent_that_reaches_outside…`, `a_change_outside…` (`rm .git`) |
| 5 | Tests alter what gets committed | The commit is the index staged before the tests; the tree id is re-checked after them | `run.rs` step 4; covered indirectly by the integrity test |
| 6 | Credentials leak to the agent or the tests | Children get an allow-listed environment. `ARGUS_FIX_KEY`, `GH_TOKEN`, `GITHUB_TOKEN`, `SSH_AUTH_SOCK` … are refused even in `pass_env`. The key in Argus is a `fix` key, not an admin key. No secret is in the handoff | `exec::tests`, `config::tests`, `runner::the_agent_and_the_tests_do_not_see…`, e2e (no key / password / e-mail in the document; fix key gets 403 on admin calls) |
| 7 | Malicious change reaches users | **Tests are a gate**: nothing is committed unless they pass. The pull request is always a **draft**; the runner has no merge code path. Human review is mandatory | `runner::failing_tests…`, `a_draft_pull_request…` |
| 8 | Repository damage | New branch only, under a required prefix; plain refspec (no `+`, no `--force`); refusal for the default and well-known long-lived branches; never checks out or resets the user's tree; refuses a dirty tree | `git::tests`, `runner::a_dirty_tree…`, draft test (remote `main` unmoved) |
| 9 | Runaway cost / noise | One attempt in progress per issue (the handoff lists attempts, the runner refuses); polling is opt-in, bounded per pass, and counts runs per issue locally; wall clocks on agent and tests kill the whole process group; the adapter passes a spend cap | `runner::polling…`, `an_agent_that_runs_out_of_time…`, e2e runner test |
| 10 | A forged report misleads the team | Reports are attributed (audit log, `created_by`), need a fix or admin key, are tenant-isolated, and are labelled as the reporter's unverified statement. A wrong "resolved" is undone by the next occurrence (`regressed`) | e2e `a_fix_attempt_links…` |

### What the runner will never do

Merge or approve a pull request; open a non-draft pull request; push to the default branch; force-push or delete a
remote ref; run on a dirty tree or modify the user's checkout; commit when a test command fails or a limit is
exceeded; pass its Argus key or repository tokens to the agent or the tests; run an agent unconfined unless the
configuration says so explicitly; take a command, a path or a limit from the handoff (everything it executes comes
from `argus-fix.toml`).

### What remains the human's responsibility

- **Review of every diff.** Tests passing means the suite did not catch a problem. A subtle backdoor that keeps
  tests green is not detectable by the runner.
- **CI exposure.** Pushing a branch usually starts CI on agent-written code. Keep secrets away from `argus/fix-*`
  branches (required approval for workflows, environment protection). The runner refuses changes to CI definitions;
  it cannot stop test code that CI itself executes.
- **The agent's own data flow.** A hosted model receives the handoff and whatever source it reads. With
  `network = true` for the agent, the sandbox does not stop it from sending data elsewhere. That channel is governed
  by the agent's tool permissions (the Claude Code adapter runs `--restricted`: no command execution, no web fetch).
- **Read access.** The sandbox confines writes and network, not reads: the agent and the tests can read what the
  user can read. Run the runner as a user (or in a container) that has no secrets on disk.
- **`mode = "none"`.** Then only the after-the-fact checks remain; writes elsewhere on the disk are not even
  detected. Use it only inside a disposable container.
- **Truth of reports.** Argus does not see the repository: "merged" and "in release R" are whatever was reported.

## Verified, and not

- The handoff schema is validated against real server output for weak (no source maps) and strong (real source map
  fixture) documents. Fix attempts are tested end to end with the existing fix-verification flow, including
  recurrence and manual supersession, and across tenants.
- The runner is tested against real git repositories with a fake agent for every stop path, and with the real
  server for handoff → attempt → merged → release → verified.
- **Claude Code adapter**: flags taken from `claude --help` of Claude Code 2.1.323 installed on the build machine.
  Run for real twice on a toy repository with the adapter binary (model alias `haiku`), once plainly and once inside
  a `sandbox-exec` profile equivalent to the runner's with `~/.claude` and `~/.claude.json` writable: both times it
  edited the file, added a test, returned the documented JSON result, and ignored an instruction planted in the
  handoff's untrusted block. One earlier call confirmed the error result shape (`is_error`, `subtype`, `errors`).
  **Not** done: a full `argus-fix-runner run` with the real agent against a real Argus server and a real project;
  any other Claude Code version; any measurement of fix quality.
- **Linux `bwrap` is implemented but has never run**: the build machine is macOS. The self-test makes a wrong
  flag fail closed (the runner refuses), but until someone runs the suite on Linux, treat the Linux sandbox as
  unverified. Windows is not supported.
- **`gh` was never called for real**: the draft-PR step is tested through an injected stand-in that records its
  arguments (`pr create --draft --base --head --title --body-file`, as printed by `gh pr create --help`). No real
  pull request was opened and no real remote was pushed to (tests push to a local bare repository).
- Not load-tested. No dashboard screen.

## Limits (deliberately open)

- No commit/blame evidence in the handoff (F2). The runner does not check that the base still contains the failing
  code; `code.repository.git_sha` is offered to the agent, nothing more.
- One agent adapter. The interface is small, but nothing else implements it.
- The runner does not track merges or releases: `merged` and the release are reported by a person or a CI step
  (`argus fix-attempt update …`).
- Poll state is a local file; in ephemeral CI it has to be cached, or an issue whose runs fail is retried on each
  pass (bounded by `max_issues_per_run`).
- The sandbox does not limit CPU, memory or disk; only wall clock.
- A failed run is not recorded in Argus (an attempt needs a commit or a PR); only the runner's log says why.
- The server trusts the reporter about the PR and the release. Verifying them would need repository access, which
  is exactly what the server must not have.
