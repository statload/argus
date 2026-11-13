-- Suspect commits and code ownership (P3 F2; docs/adr/0012, docs/protocol/commits-v1.md).
--
-- Argus has no access to a repository. The build pipeline, which has the checkout, sends the
-- facts: which commit a release was built from, the commits since the previous build (ids,
-- parents, author display name, time, subject, changed paths and changed line ranges — never
-- file contents) and the CODEOWNERS rules of that commit.
--
--   release_commit_sets  : one row per release — the commit it was built from and the range its
--                          build listed (`base_sha..head_sha`, and whether that range is whole).
--   repo_commits         : commits of the project, deduplicated by sha (a commit is immutable).
--   release_commits      : which commits a release's build listed.
--   release_owner_rules  : the CODEOWNERS rules of the release's commit, in file order
--                          (the last matching rule wins, so order is part of the data).

CREATE TABLE release_commit_sets (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  -- Exactly as SDKs report it. A release may be uploaded before its first event arrives, so
  -- there is no foreign key to `releases`.
  release          text NOT NULL,
  head_sha         text NOT NULL,
  -- The listed commits are exactly `base_sha..head_sha` when `range_complete`. NULL: the build
  -- knew no earlier build (first upload, or the previous commit was not in its clone).
  base_sha         text,
  range_complete   boolean NOT NULL,
  range_reason     text,
  platform         text,
  environment      text,
  -- Directory of the application inside the repository ('' = repository root): joins the
  -- source paths of resolved frames to repository paths.
  path_prefix      text NOT NULL DEFAULT '',
  -- What the build was configured to send about authors: none | name | name+email.
  identity         text NOT NULL CHECK (identity IN ('none', 'name', 'name+email')),
  commit_count     int NOT NULL DEFAULT 0,
  owners_source    text,
  owners_truncated boolean NOT NULL DEFAULT false,
  created_by       text NOT NULL,
  created_at       timestamptz NOT NULL DEFAULT now(),
  updated_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, release),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- "Which release was built from this commit?": follows a build's base to the build before it.
CREATE INDEX release_commit_sets_head ON release_commit_sets (project_id, head_sha);
CREATE INDEX release_commit_sets_recent ON release_commit_sets (project_id, created_at DESC);
CREATE INDEX release_commit_sets_retention ON release_commit_sets (tenant_id, created_at);

CREATE TABLE repo_commits (
  tenant_id       uuid NOT NULL,
  project_id      uuid NOT NULL,
  sha             text NOT NULL,
  parents         text[] NOT NULL DEFAULT '{}',
  -- Personal data of the repository's contributors; NULL unless the build sent it.
  author_name     text,
  author_email    text,
  committed_at    timestamptz,
  subject         text NOT NULL DEFAULT '',
  body            text,
  -- [{path, change, old_path?, hunks: [[new_start, new_count, old_start, old_count]], …}]
  files           jsonb NOT NULL DEFAULT '[]',
  files_truncated boolean NOT NULL DEFAULT false,
  -- Merge commits: the diff against each parent (line ranges only), used to carry line numbers
  -- across the merge. `files` of a merge is what the merge itself changed.
  parent_diffs    jsonb,
  -- NULL: the diff is known. Otherwise why it is not (e.g. `shallow_boundary`).
  diff_unavailable text,
  created_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, sha),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE release_commits (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  release     text NOT NULL,
  sha         text NOT NULL,
  -- Order in which the build listed it: 0 is the newest (topological order).
  position    int NOT NULL,
  PRIMARY KEY (project_id, release, sha),
  FOREIGN KEY (project_id, release) REFERENCES release_commit_sets (project_id, release) ON DELETE CASCADE
);
-- "Which releases contain this commit?" (fix attempts: the reported commit seen in a release).
CREATE INDEX release_commits_sha ON release_commits (project_id, sha text_pattern_ops);

CREATE TABLE release_owner_rules (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  release     text NOT NULL,
  position    int NOT NULL,
  pattern     text NOT NULL,
  -- Opaque strings from the file (@user, @org/team, e-mail). Empty: the path is explicitly unowned.
  owners      text[] NOT NULL DEFAULT '{}',
  line        int,
  PRIMARY KEY (project_id, release, position),
  FOREIGN KEY (project_id, release) REFERENCES release_commit_sets (project_id, release) ON DELETE CASCADE
);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['release_commit_sets', 'repo_commits', 'release_commits', 'release_owner_rules'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE, DELETE ON release_commit_sets, repo_commits, release_commits, release_owner_rules TO argus_app;
