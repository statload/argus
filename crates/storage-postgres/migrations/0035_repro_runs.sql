-- Reproduction runs (docs/adr/0040): a generated test run against a build, and what Argus made of
-- it. A runner the project operates (`argus repro run`, CI, the fix runner) reports what the run
-- observed; the server groups the observed failure exactly as an occurrence would be and stores
-- the verdict. The Argus server never runs a test and never connects to `base_url`.
--
--   state      : queued (a "run again" asked for by a dashboard writer, waiting for a runner),
--                done (a runner reported). A queued row names only an allow-listed origin.
--   purpose    : reproduce (does the failure happen on this build?) or verify_fix (does the test
--                pass on the build that carries a fix? an extra signal next to ADR 0030's).
--   status     : reproduced | failed_differently | passed | blocked; NULL while queued. Only
--                `reproduced` is ever shown as a reproduction.
--   evidence   : the observed failures as fingerprint components and message templates (never a
--                raw message), the issue's own fingerprints compared against, the grouping version.
--   outcome    : the runner's account: the test result, the blocked step and reason, steps that
--                were not confirmed, the runtime and runner versions, duration.

CREATE TABLE repro_runs (
  id              uuid PRIMARY KEY,
  tenant_id       uuid NOT NULL,
  project_id      uuid NOT NULL,
  issue_id        uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  state           text NOT NULL CHECK (state IN ('queued', 'done')),
  purpose         text NOT NULL CHECK (purpose IN ('reproduce', 'verify_fix')),
  status          text CHECK (status IN ('reproduced', 'failed_differently', 'passed', 'blocked')),
  base_url        text,
  build           jsonb NOT NULL DEFAULT '{}',
  test_sha256     text,
  fix_attempt_id  uuid REFERENCES fix_attempts(id) ON DELETE SET NULL,
  evidence        jsonb NOT NULL DEFAULT '{}',
  outcome         jsonb NOT NULL DEFAULT '{}',
  requested_by    text,
  reported_by     text,
  created_at      timestamptz NOT NULL DEFAULT now(),
  finished_at     timestamptz,
  CHECK ((state = 'queued') = (status IS NULL)),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX repro_runs_issue ON repro_runs (project_id, issue_id, created_at DESC);
CREATE INDEX repro_runs_queued ON repro_runs (project_id, created_at) WHERE state = 'queued';

ALTER TABLE repro_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE repro_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON repro_runs USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON repro_runs TO argus_app;
