# ADR 0012 — Suspect commits and code ownership

Status: accepted · 2026-11-13 · Scope: P3 F2 (also F3, F6, F12) · RFC §18, §20
Builds on ADR 0004 (tenant isolation), ADR 0007 (release order, verdicts), ADR 0008 (triage, untrusted evidence),
ADR 0010 (the server holds no repository credential)
Code: `crates/server/src/commits/` (`wire`, `rank`, `owners`, `suspects`, `observe`, `api`),
`crates/storage-postgres/src/commits.rs`, migration `0012`, `packages/build-tools/src/commits.ts`
Contract: `docs/protocol/commits-v1.md` · Proof: `crates/e2e/tests/commits.rs`,
`packages/build-tools/test/commits.test.ts`, unit tests next to each module

## The question

For an issue: in which release did it appear, which commits between the last good release and that one changed the
code on the failing path — ranked, with the evidence — and who owns that code.

## The constraint

ADR 0010 decided that the Argus server never holds repository credentials. A server-side "repository connector"
would put a read token for every customer's source code into the service that also ingests attacker-influenced
text, and would make Argus a place source code can leak from. So the server must answer **without ever reading a
repository**.

## Decision

**The build sends facts; the server only compares them with the stack.**

1. The build pipeline has the checkout. `argus-build commits` (and `withArgus` at the end of `next build`) uploads,
   per release: the commit it was built from, the commits since the previous build — ids, parents, author display
   name, time, subject, changed paths, changed **line ranges** — and the CODEOWNERS rules of that commit. Never file
   contents, never a diff body: the wire format has no field for them and unknown fields are rejected.
2. The server stores that per release (commits deduplicated per project) and, for an issue, intersects the commit
   range with the in-app frames that symbolication resolved.

### Why line ranges and not blame

`git blame` of the failing files, run by the build, would answer "who last wrote this line" exactly. It was not
chosen as the base:

- Blame cannot see **deletions**. A removed guard is the most common shape of "this commit broke it", and it leaves
  no line behind.
- Blame is per build. The baseline of a regression is chosen later, by release order and by which releases have data;
  it need not be the previous build. Per-commit hunks compose over any range; a blame does not.
- Blame of every file a build touches is expensive and unbounded in old files.

The price is that a hunk is in **its commit's** line numbers while a frame is in the **failing build's**. So every
hunk carries both sides (`[new_start, new_count, old_start, old_count]`), and the server carries a changed range
forward through the diff of each later commit — insertions and deletions above it shift it, a rename moves it to
the new path, a later rewrite of the same lines marks it `changed_then_changed_again`. Without that step a
`line_overlap` would be wrong whenever any later commit in the range touched the file above the line
(`rank::tests::lines_are_carried_to_the_failing_build_through_later_commits`).

Merges need one more thing. A merge commit's own change is its combined diff (conflict resolutions), which is what
it is a suspect for. But lines of a commit on a merged branch reach the failing build *through* the merge, so the
build also sends the diff of the merge against each parent (ranges only, bounded). When that is missing or cut,
the commits behind it are reported per file with the reason — never with a guessed line.

### Which release, which baseline

- **Target**: the newest `regressed` verdict of the issue, else the release that `introduced` it, else one that
  `escalated` it (ADR 0007). Without a verdict: the first release it was seen in — answered, with the basis
  `first_seen` and a warning that this is an observation, not a verdict. `?release=` names one explicitly.
- **Baseline**: the nearest release first seen before the target in the same environment + platform (ADR 0007's
  order) **that has commit data**. This is not ADR 0007's statistical baseline, which skips low-traffic releases:
  for a commit range "the build before" is what matters. Releases without commit data in between are named, and the
  range then also holds their commits.
- **A baseline nobody saw.** The release order only knows releases that reported events. A first deployment, or a
  previous release that ran clean and sent nothing (found in the real run: a Node service with no telemetry on
  successful requests), leaves no earlier release in the order. Then the bracket is what the target's build declared
  — the commit of its previous build (`baseline_basis: previous_build`). The range is exact; that the issue was
  absent before it is not something Argus observed, and the answer says so instead of calling the range incomplete.
- **Range**: the target's uploaded list is exactly `base..head` of its build. If that base is the baseline's commit,
  that is the range. If not, the list of the build whose head was that base is added, and so on (≤ 20 builds) until
  the baseline's commit is reached; the baseline and its ancestors inside the collected set are removed. A chain
  that does not reach the baseline makes the range **incomplete**, with the build and commit where it ended.
  Two releases from one commit give an empty, complete range ("no code changed"); a release built from a commit an
  earlier build already listed is called a rollback and lists nothing as new.

A build picks its base by asking the server for the commits of earlier builds and taking the newest one that is an
**ancestor** of its own HEAD — never a commit from another branch, which would put that branch's commits into the
range.

### Scoring

Ordinal strength with evidence, strongest first; no number, no "confidence":

| | |
|---|---|
| `line_overlap` | changed lines (carried to the failing build) contain the line of an in-app frame |
| `function_overlap` | changed lines within 20 lines of a frame's line |
| `file_overlap` | the frame's file, further away — or lines that could not be carried |
| `in_range_only` | nothing on the stack: listed, not a suspect |

Tie-breaks: the failure site before callers; plain change before deletion-adjacent, whole-file addition and
rewritten-later; path matched through the prefix before a suffix match; smaller distance; newer commit.

`function_overlap` is honest about what it is. Source maps have no scopes and symbolication only *names* the
enclosing function, so the server does not know where a function begins or ends. Twenty lines is a fixed window
(about a screen); the evidence says "proximity, function boundaries unknown". If frames ever carry function ranges,
the rule becomes exact without changing the label.

Paths: a frame says `src/offer.ts`, the repository says `apps/web/src/offer.ts`. The build sends where the app is
inside the repository (`path_prefix`, by default where the build ran: `git rev-parse --show-prefix`) and keeps
repository paths in the upload, because CODEOWNERS and shared packages are repository-relative. A suffix match
(absolute runtime paths, a wrong prefix) is allowed for at least two segments and labelled.

### Ownership

- Owners of the files of the top in-app frames: the CODEOWNERS rules **of the failing build's commit**, last
  matching rule wins, a rule without owners leaves the path unowned. The build parses the file; both sides
  implement the same pattern rules (tested with the same cases). Owners stay the opaque strings of the file.
- `last_changed_in_range`: the newest commit of the known range that changed the file, and the newest whose change
  still covers the frame's line. This is **not a blame**; a line last changed before the range was changed by a
  commit Argus was never sent, and the answer says so.

### Fix attempts become observable (F3)

ADR 0010 left "merged" and "in release R" as the reporter's word. Now a reported `commit_sha` /
`merge_commit_sha` that a release's build lists is marked `observed` (first release, and whether the *reported*
release is seen to contain it, following the builds its range is based on); fix verification says
`fix_release_basis: observed | reported`. Computed at read time. An observation never moves an attempt's state and
never resolves an issue: that still takes a report, so a commit that merely appears in a release cannot close
anything by itself. "Not observed" is not "absent": a squash or rebase changes the id.

### Surfaces

`POST/GET /v1/releases/{release}/commits` (upload key), `GET …/releases/{release}/commits`,
`GET …/issues/{issue}/suspect-commits`; a summary in the investigation bundle; `code.suspect_commits` and
`code.owners` in the handoff (additive: `schema_version` stays 1, the schema validates old and new documents); MCP
`get_suspect_commits`; the same tool in the triage agent's fixed tool set, with `commit:<sha>` references citable
exactly when an answer showed the commit (the agent's eighth tool, next to ADR 0011's `get_causal_graph`; prompt
version 3).

## Privacy and security

- **Personal data of contributors.** `identity`: `none` | `name` (default) | `name+email`, chosen by the build and
  enforced by the server (fields beyond the declared mode are dropped, not stored). The committer is never sent.
  Message bodies are off by default. Subjects are free text.
- **Model provider.** With the triage agent enabled (ADR 0008), commit ids, subjects, paths and line ranges can
  reach the model provider as evidence. Author names, addresses and CODEOWNERS owner strings cannot: they are removed
  from every answer the agent reads.
- **No source code** at rest in Argus: paths and line numbers only. Paths and subjects can themselves be
  sensitive; a team that cannot send them cannot use this feature, and `uploadCommits: false` turns it off.
- **Untrusted input twice over.** The upload is validated and bounded (4 MiB, 500 commits, 500 files, 200 hunks;
  refused whole, never cut). And what it contains is text written by people in a repository: subjects, names, paths
  and owner strings are labelled untrusted in every answer, listed in the handoff's `untrusted.fields`, rendered as
  inline code in Markdown, and wrapped like all evidence for the triage model.
- **Upload key only**, tenant from the credential, FORCE row level security on the four tables. An upload key can
  already register artifact sets for a release; it can now also assert the release's commits — a forged upload can
  mislead a suspect list, it cannot read or change anything else.
- **The build tool** calls the local `git` with argument arrays (no shell), rejects anything but a hexadecimal id
  as a revision, and switches off external diff drivers and textconv filters.
- Retention follows the release rollups (90 days).

## What it cannot conclude

- **Cause.** Overlap is where to look first. A commit can break code it never touches; the top suspect is not a
  culprit.
- **No-commit causes.** Configuration, flags, data, infrastructure, a dependency resolved at build time (a lockfile
  change is listed like any other file, without knowing what it pulled in).
- **Anything older than the range**, and anything in a range that is incomplete (shallow clone, first build, a
  release without commit data) — stated per answer.
- **Unresolved frames.** Without source maps there is no file and no line: the answer lists the range and says it
  cannot be compared.
- **Functions.** Only proximity.
- **A sample from another build.** Lines are compared only against a sample event of the target release (or of a
  release built from the same commit). If none is retained (30 days), overlap is per file.
- **People.** Owner strings are not resolved; a display name is whatever git had.

## Considered and rejected

- *A repository connector on the server*: contradicts ADR 0010.
- *Blame as the base*: above.
- *Keying commit data by artifact set* instead of release: exact per build, but releases are what verdicts, release
  order and fix verification use, and native/OTA builds of one release share its commit. One release = one commit
  is enforced instead (`409`), which is also what makes a range between two releases well defined.
- *A numeric score*: it would be read as a probability nobody measured.
- *Parsing function boundaries on the client*: language-specific parsers in a build tool, for a label that
  proximity already carries honestly.

## Verified, and not

- Build side: 22 tests against real temporary git repositories (linear history, merge with a hand-resolved
  conflict and a clean merge, rename, delete, shallow clone incl. the edge commit, monorepo prefix, CODEOWNERS
  parsing / precedence / location, bounds and truncation, identity modes, hostile file names and revisions, upload
  flow, CLI, `withArgus` hook and failure policy).
- Server side: unit tests for carrying lines, scoring, paths, owners and upload validation; 8 end-to-end tests
  through real ingest and the source-map fixture (ranking, evidence, owners, bundle, handoff schema, triage tool and
  refs, weak and empty answers, chained and incomplete ranges, a baseline that never reported, rollback, same commit,
  observed fix commit, tenant
  isolation, idempotency, limits, retention).
- One real run: `examples/next-trpc` built twice with `withArgus` (real `next build`) in a scratch git repository
  with the app in a subdirectory, against a local server: the commit that changed the failing line ranked first with
  `line_overlap` through the real source maps and the detected path prefix; owners resolved; the same answer through
  the bundle, the handoff and the real MCP stdio server (`docs/STATUS.md`, "F2 gerçek koşusu").
- **Not** done: a real monorepo with long-lived branches and octopus merges; git older than 2.30; Windows paths;
  GitLab `CODEOWNERS` sections (skipped and counted, not interpreted); load (a 1000-commit range is the cap, not a
  measured case); any measurement of how often the top suspect is the cause.
- No dashboard screen.

## Limits (deliberately open)

- The builds of a release must upload: there is no backfill for releases that predate this, and no server-side
  fetch.
- `withArgus` uploads commits only with a release name (`ARGUS_RELEASE` or the `release` option) and inside a git
  checkout; Docker builds without `.git` send nothing and say so.
- Native builds (EAS, Gradle, Xcode) have no hook yet: run `argus-build commits --release …` as a CI step.
- Copies are reported as additions; renames are what `git -M` detects, so a move with heavy edits is a delete and an
  add, and the added file's every line then counts as changed (`whole_file_added`).
- A commit listed for the first time at the edge of a shallow clone has no diff until a later build with more
  history sends it.
