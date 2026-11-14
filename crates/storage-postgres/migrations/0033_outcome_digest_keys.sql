-- The per-project key of the outcome digests (docs/adr/0039 §Privacy). Ingest replaces the
-- business key and the compared values of an outcome signal by HMAC-SHA256 digests under this
-- key before anything is stored, and the worker digests the attributes a rule compares with it.
-- Random per project, created on first use, never returned by any API: a digest of a
-- low-entropy value (an amount) can only be tried with this row in hand. Not rotated: a new key
-- would make every open expectation's fulfilment look like another key.

CREATE TABLE outcome_digest_keys (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL PRIMARY KEY,
  key         bytea NOT NULL CHECK (length(key) = 32),
  created_at  timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
ALTER TABLE outcome_digest_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE outcome_digest_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON outcome_digest_keys
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
-- Created and read, never changed or deleted by the application.
GRANT SELECT, INSERT ON outcome_digest_keys TO argus_app;
