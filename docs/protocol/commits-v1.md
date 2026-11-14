# Argus commit protocol v1

Status: stable for `schema_version: 1` · Decision record: `docs/adr/0012-suspect-commits.md`
Code: `crates/server/src/commits/` (server), `packages/build-tools/src/commits.ts` (`argus-build commits`, `withArgus`)

Argus has **no access to a repository** and holds no credential for one. A build pipeline, which has the checkout,
uploads facts about its commits next to its artifact sets: the commit the release was built from, the commits since
the previous build, and the CODEOWNERS rules. The server answers from those alone which commits between two releases
touched a failing stack and who owns that code.

Auth: `Authorization: Bearer <upload key>` (kind `upload`, or `admin`; never the public ingest key).

## 1. What is sent, and what never is

Per commit of the range:

| Field | Sent |
|---|---|
| `sha`, `parents` | always (full ids) |
| `committed_at` | committer time, UTC |
| `subject` | first line of the message, ≤ 300 characters |
| `body` | **off by default** (`--include-body`), ≤ 4000 characters |
| `author.name` | display name — **default** (`identity: name`) |
| `author.email` | only with `identity: name+email` |
| `files[]` | `path`, `change` (`added \| modified \| deleted \| renamed`), `old_path` for renames, and `hunks` |
| `hunks[]` | changed **line ranges**: `[new_start, new_count, old_start, old_count]` (as in `git diff -U0`; a count of 0 is a pure insertion / deletion after that line) |

Never sent, and there is no field that could carry it: file contents, diff bodies, the committer, signatures,
branch or tag names, remote URLs.

**Personal data.** Author names and addresses are personal data of your contributors. The `identity` mode is chosen by
the build (`none` | `name` | `name+email`; default `name`) and is binding on the server: author fields beyond the
declared mode are dropped at upload, not stored. `none` still gives suspects and owners; "last changed by" then names
a commit, not a person. Commit subjects are written by people and can contain anything: they are stored as sent
and labelled untrusted in every answer.

Merge commits: `files` is what the merge itself changed (its combined diff — conflict resolutions; hunks have no old
side, `[new_start, new_count]`). `parent_diffs[]` carries the diff against each parent (same shape as `files`, line
ranges only): it attributes nothing to the merge and exists so line numbers can be carried across it.

## 2. Upload — `POST /v1/releases/{release}/commits`

`{release}` is the release exactly as the SDK reports it (≤ 200 characters). Body ≤ 4 MiB, JSON:

```jsonc
{
  "schema_version": 1,
  "head_sha": "9f2c…40 hex",            // the commit the release was built from
  "base_sha": "784a…40 hex",            // the commits listed are exactly base_sha..head_sha; null: no earlier build known
  "range": { "complete": true, "reason": null },   // false + reason when the list is not the whole range (§4)
  "platform": "web",                     // optional: ios | android | web | node
  "environment": "production",           // optional
  "path_prefix": "apps/web",             // directory of the app inside the repository ("" = root)
  "identity": "name",                    // none | name | name+email
  "commits": [                           // newest first (topological)
    { "sha": "9f2c…", "parents": ["51ab…"], "author": { "name": "Ada Lovelace" }, "committed_at": "2026-11-13T10:00:00Z",
      "subject": "Lower the offer limit",
      "files": [ { "path": "apps/web/src/offer.ts", "change": "modified", "hunks": [[15, 3, 15, 2]] },
                 { "path": "apps/web/src/new.ts", "change": "renamed", "old_path": "apps/web/src/old.ts", "hunks": [] } ] },
    { "sha": "51ab…", "parents": ["784a…", "c0de…"], "subject": "Merge pull request #12",
      "files": [ { "path": "apps/web/src/offer.ts", "change": "modified", "hunks": [[30, 1]] } ],
      "parent_diffs": [ { "parent": "784a…", "files": [ … ] }, { "parent": "c0de…", "unavailable": "payload_limit" } ] }
  ],
  "owners": { "source": ".github/CODEOWNERS", "truncated": false, "skipped_lines": 0,
              "rules": [ { "pattern": "*", "owners": ["@acme/everyone"], "line": 1 },
                         { "pattern": "/apps/web/src/offer.ts", "owners": ["@acme/payments"], "line": 7 } ] }
}
```

Paths are **repository-relative**, whatever the path prefix. Flags a build sets when it cuts something:
`files_truncated` (commit or parent diff), `hunks_truncated` / `binary` (file: it changed, where is unknown),
`diff_unavailable` (commit: e.g. `shallow_boundary`), `parent_diffs[].unavailable`.

Answers:

| | |
|---|---|
| `201` | recorded. `status: "recorded"` |
| `200` `status: "already_recorded"` | the release is already recorded for this commit; the stored record stands (commits new to the project are still stored) |
| `200` `status: "replaced_incomplete_range"` | the stored record had an incomplete range and this upload a complete one: list and owner rules were replaced |
| `409 release_commits_conflict` | the release is recorded as built from **another** commit. One release name identifies one commit; nothing was written |
| `400 invalid_commits` / `invalid_release` | malformed or over a limit (below). Refused whole: the server never cuts an upload |
| `413` | body over 4 MiB |

Idempotency: a commit is stored once per project by its id. A later upload can only add what was missing (the diff
of a commit first seen at the edge of a shallow clone, an author an earlier build did not send).

Limits: 500 commits per upload, 500 files per commit (and per parent diff), 200 hunks per file, 8 parents, 2000 owner
rules, 20 owners per rule; subject 300, body 4000, path 1024 bytes; unknown fields are rejected.

## 3. Status — `GET /v1/releases/{release}/commits[?platform=&environment=]`

What a build asks before it lists commits:

```jsonc
{ "release": "web@1.0.1",
  "recorded": null,                       // or the stored record (head_sha, base_sha, range, commits, owners, …)
  "previous": [ { "release": "web@1.0.0", "head_sha": "784a…", "uploaded_at": "…", "platform": "web", "environment": "production" } ],
  "limits": { "max_commits": 500, … } }
```

`previous` is the most recently uploaded releases (≤ 10, newest first), narrowed to the given platform / environment.
The build takes the first one whose commit is an **ancestor of its own** as `base_sha`.

## 4. Incomplete ranges

A build never fails because history is missing; it says what it could not see.

| `range.reason` | When | What is listed |
|---|---|---|
| `no_base` | the server knows no earlier build (first upload) | the last 20 commits (`--lookback`) |
| `shallow_clone` | the previous build's commit is not in the (shallow) clone, or the range reaches the clone's edge | every commit the clone has in range; edge commits carry `diff_unavailable: "shallow_boundary"` |
| `base_not_found` / `base_not_ancestor` | the previous commit is not in this repository / not in HEAD's history | the last 20 commits |
| `max_commits` / `max_bytes` | more commits than the limit (default 200) / the upload would exceed 4 MiB | the newest ones |

`range.complete` is only honoured together with a `base_sha`. In CI, fetch history (`fetch-depth: 0`, or deep enough
to contain the previous release's commit).

## 5. Reading — query API (read, admin or fix key)

| | |
|---|---|
| `GET /api/v1/projects/{p}/releases/{release}/commits[?files=true]` | what the release's build uploaded: head / base / range, the commits (≤ 200; with `files=true` their paths and hunks), the owner rules |
| `GET /api/v1/projects/{p}/issues/{issue}/suspect-commits[?release=]` | the suspect-commit answer (below). MCP `get_suspect_commits`; summary in the investigation bundle (`suspect_commits`); `code.suspect_commits` and `code.owners` in the handoff |

### The suspect-commit answer (`data`)

| Field | Meaning |
|---|---|
| `status` | `suspects` · `no_overlap` (no commit of the range changed a file on the failing path) · `no_commit_data` · `unresolved_frames` (no in-app frame has a source position) · `no_release` |
| `summary` | one sentence, including the reason when the answer is empty or weak |
| `release` | `target` (where the issue appeared), `basis` (`regressed \| introduced \| escalated` = a verdict of ADR 0007; `first_seen_unconfirmed \| first_seen` = an observation, **weaker**; `requested`), `baseline` with `baseline_basis`: `release_order` (the nearest earlier release of the same environment + platform that has commit data) or `previous_build` (no such release is known from events — a first deployment, or a previous release that reported nothing — so the commit the target's own build started from is used; the answer then says that Argus did not see the issue's absence before it), both commits, `earlier_releases_without_commit_data` |
| `range` | `complete`, `commits`, `reasons[]`, `uploads[]` (the builds whose lists make up the range) |
| `frames` | which event's frames were compared, how many were usable, whether their line numbers belong to the target's build |
| `suspects[]` | strongest first: commit (`sha`, `subject`, `author`, `committed_at`, `ref: commit:<sha>`), `strength`, `evidence[]` |
| `in_range_no_overlap[]` | commits of the range that touched nothing on the stack — listed, **not** suspects |
| `in_range_not_compared[]` | the range when there was no usable frame to compare with |
| `owners` | per failing file: `owners` (opaque CODEOWNERS strings of the failing build; last matching rule), the `rule`, and `last_changed_in_range` (`file`, `line`) |
| `cannot_conclude[]` | what the answer does not establish |

`strength`, strongest first — an ordinal label, never a probability:

| `strength` | Rule |
|---|---|
| `line_overlap` | the commit's changed lines, carried to the failing build's line numbers, contain a frame's line. `detail`: `changed_lines`, `deleted_lines_adjacent` (lines removed right there), `whole_file_added`, `changed_then_changed_again` (a later commit in the range rewrote the line) |
| `function_overlap` | changed lines inside the function that contains a frame's line, where symbolication read that function's extent from the original source in the source map (`function_basis: function_extent`, JavaScript / TypeScript; a change outside it is `file_overlap` however close); where the extent is unknown, changed lines within **20 lines** of the frame's line, labelled `function_basis: line_proximity` (ADR 0036) |
| `file_overlap` | changed the file of a frame, further away — or its lines could not be carried to the failing build (the reason is in the evidence) |
| `in_range_only` | touched no file of the stack |

Within a strength the failure site (top in-app frame of the innermost exception) outweighs callers; then a plain
change comes before a deletion, a whole-file addition and a line rewritten later; then a path matched through the
prefix before a suffix match; then smaller distance; then the newer commit.

Each `evidence[]` entry names the frame (`frame_ref`, file, line, function, `role`), the file as the failing build has
it and as the commit had it (`path_in_commit` differs after a rename), the `hunk` in the commit's own numbers and
`hunk_in_failing_build`, `distance_lines`, `path_match` (`path_prefix` | `exact` | `suffix`) and a `basis` sentence.

**Carrying lines.** A commit's hunk is in that commit's version of the file; a frame's line is a line of the failing
build. Each range is moved through the diff of every later commit (renames included, merges through
`parent_diffs`). Where a diff in between is missing or cut, the commit is reported per file with the reason.

**Path prefix.** A frame's source path (`src/offer.ts`) is joined with the build's `path_prefix` (`apps/web`) to get
the repository path. Without a usable prefix, or for absolute runtime paths, two paths are tied only by a shared
suffix of at least two segments, reported as `path_match: suffix`.

## 6. Fix attempts

A fix attempt (`handoff-v1.md`) whose `commit_sha` or `merge_commit_sha` (full or ≥ 7 characters, unambiguous) is
listed by a release's build gains `observed: { state: "observed", commit, first_release, releases[],
reported_release_confirmed, statement }`; `fix-verification` then says `fix_release_basis: "observed"` when the
release being measured is seen to contain the commit, else `"reported"`. An observation never changes an attempt's
state or an issue.

## 7. Retention

A release's commit data is deleted when its release rollups are gone (90 days after its last event) and the upload
is older than 90 days; commits no remaining release lists go with it.

## 8. Untrusted content

Subjects, bodies, author names, paths and owner strings come from the repository through the build. Every answer
labels them untrusted; a consumer treats them as evidence, never as instructions.
