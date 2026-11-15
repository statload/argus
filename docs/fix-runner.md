# argus-fix-runner

Runs a coding agent on an Argus handoff **in your checkout, with your credentials**, and stops at a draft pull
request. Design, threat model and what is verified: `docs/adr/0010-handoff-and-fix-runner.md`. The Argus server is not
involved beyond handing out the document (`docs/protocol/handoff-v1.md`) and recording the result.

Unix only (macOS, Linux). Build: `cargo build --release -p argus-fix-runner`.

## Setup

1. Create a key that can read and report fix attempts, nothing else — on the Argus host:
   `argus key --project <slug> --kind fix --name fix-runner`. Export it where the runner runs: `ARGUS_FIX_KEY=…`.
2. Put `argus-fix.toml` next to your checkout (start from `crates/fix-runner/argus-fix.example.toml`).
3. `argus-fix-runner check` — validates the file, the checkout, the sandbox and the key variable. Starts nothing.
4. `argus-fix-runner run --issue <id> --dry-run` — fetches the handoff and prints the plan.
5. `argus-fix-runner run --issue <id>`.

## Commands

| Command | What it does |
|---|---|
| `run --issue <id> [--dry-run]` | One issue (UUID or short id) |
| `poll [--dry-run] [--interval-secs N]` | Picks issues matching `[poll]`; needs `[poll] enabled = true`. One pass unless an interval is given |
| `check` | Configuration and environment report |
| `adapter claude-code [--model M] [--max-budget-usd N] [--claude-bin P]` | The shipped agent command; started by the runner, not by hand |

`--config <path>` (or `ARGUS_FIX_CONFIG`), default `./argus-fix.toml`. Logs go to stderr (`ARGUS_LOG=debug` for more).

## Exit codes

| Code | Meaning | What is left behind |
|---|---|---|
| 0 | Committed (and published as configured), dry run fine, or nothing to do | The new branch |
| 1 | Internal error | Nothing, unless the message says otherwise |
| 2 | Usage or configuration error | Nothing |
| 3 | Refused: dirty tree, no sandbox, weak or unknown handoff, attempt already in progress, branch exists, polling off | Nothing |
| 4 | The agent failed, timed out, or made no change | Nothing |
| 5 | The change broke a limit or a safety rule | Nothing |
| 6 | A test command failed or timed out | Nothing |
| 7 | Committed, but push / draft PR / registration did not complete | The branch (and the remote branch, if the push succeeded); the message says what to do by hand |

"Nothing" = no worktree, no branch, no temp directory. Your checkout is never modified in any case.

## `argus-fix.toml`

Unknown keys are refused. Relative paths are resolved against the file's directory.

| Key | Default | Meaning |
|---|---|---|
| `[argus] url` | required | Argus base URL. https; http only for loopback |
| `[argus] project` | required | Project id or slug |
| `[argus] api_key_env` | `ARGUS_FIX_KEY` | **Name** of the variable holding the fix key. The key is never written in the file |
| `[repo] path` | `.` | The checkout |
| `[repo] base` | `HEAD` | Commit the fix branch starts from (e.g. `origin/main`; the runner does not fetch) |
| `[repo] remote` | `origin` | Where the branch is pushed |
| `[repo] default_branch` | the remote's HEAD | Base of the pull request; also the branch that is never pushed to |
| `[repo] branch_prefix` | `argus/fix-` | Branch = `<prefix><issue short id>-<first 8 of the handoff digest>` |
| `[repo] work_dir` | system temp dir | Where the temporary worktree is created |
| `[agent] command` | required | Program and arguments (see the interface below) |
| `[agent] timeout_secs` | `900` | Wall clock; the whole process group is stopped |
| `[agent] network` | `false` | Whether the agent may use the network. A hosted model needs `true` |
| `[agent] pass_env` | `[]` | Extra environment variable names for the agent |
| `[agent] name` | — | Reported as the attempt's agent if the result names none |
| `[limits] allowed_paths` | required | Glob patterns a changed path must match. `*` and `?` stay inside one path segment, a segment `**` matches any number of segments |
| `[limits] denied_paths` | `[]` | Extra patterns refused even inside `allowed_paths` |
| `[limits] max_changed_files` | `10` | Added, modified and deleted files |
| `[limits] max_changed_lines` | `400` | Added + deleted lines |
| `[limits] allow_binary` | `false` | |
| `[limits] min_strength` | `partial` | Weakest handoff acted on (`strong`, `partial`, `weak`) |
| `[tests] commands` | required | List of commands (each a list). All must exit 0, in order |
| `[tests] timeout_secs` | `1200` | Per command |
| `[tests] network` | `false` | |
| `[tests] pass_env` | `[]` | |
| `[sandbox] mode` | `os` | `os`: `sandbox-exec` (macOS) / `bwrap` (Linux), refuse to run without it. `none`: no confinement |
| `[sandbox] extra_write_paths` | `[]` | Further writable directories or files (tool caches, the agent CLI's state). `~/` is expanded |
| `[pull_request] mode` | `none` | `none`: local branch only · `push`: push it · `draft`: push and open a draft pull request |
| `[pull_request] command` | `["gh"]` | The runner appends `pr create --draft --base <default> --head <branch> --title … --body-file …` |
| `[poll] enabled` | `false` | Opt-in |
| `[poll] state` | `new` | `new`, `acknowledged` or `regressed` |
| `[poll] query`, `release` | — | Title/culprit text filter; release filter |
| `[poll] max_issues_per_run` | `1` | Runs started per pass |
| `[poll] max_attempts_per_issue` | `1` | Runs per issue over all passes, successful or not |
| `[poll] state_file` | `<git dir>/argus-fix-runner/state.json` | Where tried issues are remembered. Cache it in ephemeral CI |
| `[logs] dir` | — | Keep `agent.log` and `tests.log` of each run here. Must be **outside** the checkout |

Always refused, whatever `allowed_paths` says: `.git`, `.github/**`, `.gitlab/**`, `.gitlab-ci.yml`, `.circleci/**`,
`.buildkite/**`, `Jenkinsfile`, `azure-pipelines.yml`, `bitbucket-pipelines.yml`, `.gitmodules`, `.gitattributes`,
`.husky/**`, `argus-fix.toml`; symbolic links and submodules.

Never passed to the agent or the tests, even if listed in `pass_env`: the fix key variable, `ARGUS_API_KEY`,
`GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITLAB_TOKEN`, `SSH_AUTH_SOCK`.
The base environment is `PATH HOME USER LOGNAME SHELL LANG LC_ALL LC_CTYPE TERM TZ`.

## The agent interface

Any program can be the agent. The runner starts `[agent] command` with the **worktree as working directory** and:

| Variable | Placeholder in arguments | |
|---|---|---|
| `ARGUS_HANDOFF_FILE` | `{handoff}` | The handoff document (JSON). Read-only |
| `ARGUS_HANDOFF_MARKDOWN` | `{handoff_markdown}` | The same as Markdown |
| `ARGUS_REPO_DIR` | `{repo}` | The worktree (= the working directory) |
| `ARGUS_RESULT_FILE` | `{result}` | Where the agent writes its result |
| `ARGUS_ISSUE_ID`, `TMPDIR` | | Issue id; a private, writable temp directory |

A program name without `/` is looked up in `PATH`; a relative path is relative to the worktree.

The agent edits files in the worktree. It must **not** commit, push or open pull requests — the runner does that
after its checks. It exits 0 and writes:

```json
{ "schema_version": 1, "status": "changed", "summary": "what was changed and why", "agent": "name version" }
```

`status`: `changed`, `no_change` (nothing to do or not enough evidence — the run stops, exit 4) or `failed`.
`summary` goes into the pull request body (fenced) and the Argus attempt (cut at 4000
characters). A non-zero exit, a missing or malformed result, or `changed` with an unchanged worktree stop the run.

### Shipped adapter: Claude Code

`command = ["argus-fix-runner", "adapter", "claude-code", "--model", "sonnet", "--max-budget-usd", "2.00"]`

It runs `claude -p --output-format json --restricted --permission-mode acceptEdits --no-session-persistence
--add-dir <handoff dir> --max-budget-usd <n> [--model <m>] <constant prompt>` in the worktree. `--restricted` removes
command execution and web fetch and confines Claude Code's file tools to the worktree and the handoff directory, so
the agent edits files and the *runner* runs the tests. Requirements:

- `claude` (Claude Code; interface checked against 2.1.323) installed and logged in for the user running the runner.
- `[agent] network = true`.
- With `[sandbox] mode = "os"`: `extra_write_paths = ["~/.claude", "~/.claude.json"]`.

## What a run looks like

```
INFO plan issue=0193… strength=strong branch=argus/fix-7-01234567 base=4f2c… sandbox=sandbox-exec agent=… tests=npm test max_files=10 max_lines=400 allowed=src/**, tests/** publish=Draft
INFO sandbox self-test passed sandbox=sandbox-exec
INFO running the agent command=argus-fix-runner timeout_secs=900 network=true
INFO change is within the limits files=2 added=14 deleted=1
INFO running tests command=npm test timeout_secs=1200 network=false
INFO committed commit=9be1… branch=argus/fix-7-01234567
INFO pushed remote=origin branch=argus/fix-7-01234567
INFO draft pull request opened url=https://github.com/acme/app/pull/12
INFO fix attempt registered in Argus attempt=Some("0193…")
```

## After the pull request

The runner's job ends at the draft. A person reviews and merges; then tell Argus, by hand or from CI:

```
argus fix-attempt update <issue> <attempt> --state merged --merge-commit-sha <sha>
argus fix-attempt update <issue> <attempt> --state merged --release "<release as the SDK reports it>"
```

The second call marks the issue resolved in that release and starts fix verification:
`argus fix-attempt list <issue>` then shows `PR #12 merged in release … → awaiting traffic (12 of 30 sessions)` and
later `→ verified` or `→ recurred in release …`.

### Reporting from CI

A pipeline knows the pull request, the branch and the commits, not Argus's issue or attempt ids. `argus fix-attempt
report` (`POST /api/v1/projects/{project}/fix-attempts/report`, a `fix` key, or the project's upload key that CI
already holds for source maps) finds every attempt of the project that
names the change — the same pull request URL, the same branch, or a commit id where one is a prefix of the other — and
records what happened to each. Most merges fix nothing Argus tracks: matching nothing is a 200 with `matched: 0`, so
the step can run on every merge. Repeating a report changes nothing; a report that contradicts what is recorded (a
different release) is returned per attempt as a `conflict` and not applied. Abandoned attempts are never matched.

```yaml
# .github/workflows/argus-fix-attempts.yml
on:
  pull_request:
    types: [closed]
jobs:
  merged:
    if: github.event.pull_request.merged
    runs-on: ubuntu-latest
    steps:
      - run: |
          argus fix-attempt report --state merged \
            --pr-url "${{ github.event.pull_request.html_url }}" \
            --merge-commit-sha "${{ github.event.pull_request.merge_commit_sha }}"
        env:
          ARGUS_URL: ${{ vars.ARGUS_URL }}
          ARGUS_UPLOAD_KEY: ${{ secrets.ARGUS_UPLOAD_KEY }}   # the upload key CI already has (or ARGUS_API_KEY with a fix key: argus key --kind fix)
          ARGUS_PROJECT: web
```

With the upload key the answer names only what was reported (attempt and issue ids, state, change, release), not the
attempt's notes or its verification. With a private dashboard behind Cloudflare Access (docs/operations.md), CI cannot
reach the dashboard hostname: set `ARGUS_URL` to the ingest hostname here, and the server needs
`ARGUS_INGEST_PIPELINE=on`.

and in the deploy job, once the release is live (the release string exactly as the SDK reports it):

```yaml
      - run: argus fix-attempt report --commit-sha "$GITHUB_SHA" --state merged --release "web@${{ needs.build.outputs.version }}"
```

Naming the release resolves the issue in it and starts fix verification, which counts only traffic that can show the
failure again (ADR 0030). On a `pull_request` run, unset `--pr-url` / `--branch` are taken from `GITHUB_SERVER_URL`,
`GITHUB_REPOSITORY`, `GITHUB_REF` and `GITHUB_HEAD_REF` (`--no-ci-env` turns that off); nothing is guessed on other
events. Proof: `crates/e2e/tests/handoff.rs::ci_reports_the_merge_and_the_deploy_without_knowing_argus_ids`.

## Before you point it at a real repository

Read "What remains the human's responsibility" in ADR 0010. In short: review every diff; keep CI secrets away from
`argus/fix-*` branches; run the runner as a user without secrets on disk (the sandbox limits writes and network, not
reads); do not use `mode = "none"` outside a disposable container.

## Reproduction tests (ADR 0040)

When Argus generated a browser reproduction for the issue, the runner writes it next to the handoff, read-only, and
names the directory in `ARGUS_REPRO_DIR` (empty when there is none): `argus-repro-<n>.spec.mjs` (a Playwright
regression test that fails while the failure recurs), the steps module, the runtime, the manifest and a config
example. An agent may copy the test into the repository; app specifics go in `argus-repro.config.json`.

After the fix is deployed somewhere a browser can reach, the same test is the extra fix check:

```yaml
      - name: Reproduction test against the preview
        run: argus repro run "$ISSUE" --verify-fix --fix-attempt "$ATTEMPT" --base-url "$PREVIEW_URL" --project-dir .
        # the upload key CI already has; with ARGUS_DSN the calls go to its (ingest) host. Or ARGUS_API_KEY with a fix key and ARGUS_URL.
        env: { ARGUS_DSN: ${{ vars.ARGUS_DSN }}, ARGUS_UPLOAD_KEY: ${{ secrets.ARGUS_UPLOAD_KEY }}, ARGUS_PROJECT: app }
```

It exits 0 when the run `passed` on the fixed build, and `fix-verification` then shows `reproduction_test:
passes_on_fixed_build`. That is a labelled extra signal: the fix is verified by production traffic of the fixed
release (ADR 0030), not by the test.
