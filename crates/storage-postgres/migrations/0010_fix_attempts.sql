-- Agent handoff and fix attempts (P3 F12 / F3, P4 E2; docs/adr/0010).
--
-- Argus never changes code and holds no repository credential. What it stores is the report of
-- somebody else's change: "this pull request / commit is an attempt to fix this issue", its
-- state, and — once the release that carries it is named — the link to fix verification.
--
--   fix_attempts : one row per reported attempt. `tracked_resolved_at` equals the issue's
--                  `resolved_at` for as long as the attempt is the fix that verification
--                  measures; a later manual state change breaks the equality and the attempt
--                  reads as superseded without any row being rewritten.
--   api key kind `fix` : reads like a read key and may report fix attempts, nothing else. The
--                  key a fix runner holds sits next to a code-writing agent that reads
--                  attacker-influenced text, so it must not be an admin key.

ALTER TABLE api_keys DROP CONSTRAINT api_keys_kind_check;
ALTER TABLE api_keys ADD CONSTRAINT api_keys_kind_check CHECK (kind IN ('ingest', 'upload', 'read', 'admin', 'fix'));
ALTER TABLE api_keys ADD CONSTRAINT api_keys_fix_project_scoped CHECK (kind <> 'fix' OR project_id IS NOT NULL);

CREATE TABLE fix_attempts (
  id                   uuid PRIMARY KEY,
  tenant_id            uuid NOT NULL,
  project_id           uuid NOT NULL,
  issue_id             uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  state                text NOT NULL DEFAULT 'opened' CHECK (state IN ('opened', 'merged', 'abandoned')),
  pr_url               text,
  -- Parsed from the URL (…/pull/12, …/merge_requests/12) for display; never trusted as an identity.
  pr_number            int,
  commit_sha           text,
  branch               text,
  -- Free text written by whoever reported the attempt (usually a coding agent): untrusted.
  agent                text,
  summary              text,
  merge_commit_sha     text,
  -- The release that carries the fix, exactly as SDKs report it. Set once.
  release              text,
  tracked_resolved_at  timestamptz,
  -- Digest of the handoff document the attempt was made from, when the reporter sent it.
  handoff_digest       text,
  created_by           text NOT NULL,
  updated_by           text,
  created_at           timestamptz NOT NULL DEFAULT now(),
  updated_at           timestamptz NOT NULL DEFAULT now(),
  merged_at            timestamptz,
  abandoned_at         timestamptz,
  released_at          timestamptz,
  CHECK (pr_url IS NOT NULL OR commit_sha IS NOT NULL),
  CHECK (release IS NULL OR state = 'merged'),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- Reporting the same pull request (or, without one, the same commit) twice is one attempt: a
-- runner that retries after a lost response must not create a second row.
CREATE UNIQUE INDEX fix_attempts_pr ON fix_attempts (issue_id, pr_url) WHERE pr_url IS NOT NULL;
CREATE UNIQUE INDEX fix_attempts_commit ON fix_attempts (issue_id, commit_sha) WHERE pr_url IS NULL;
CREATE INDEX fix_attempts_issue ON fix_attempts (project_id, issue_id, created_at DESC);
-- An attempt reported against an issue that was later merged into another one is read through
-- the surviving issue; this keeps that lookup off a scan of `issues`.
CREATE INDEX issues_merged_into ON issues (merged_into) WHERE merged_into IS NOT NULL;

ALTER TABLE fix_attempts ENABLE ROW LEVEL SECURITY;
ALTER TABLE fix_attempts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON fix_attempts USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON fix_attempts TO argus_app;
