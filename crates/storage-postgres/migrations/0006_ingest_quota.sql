-- Per-project ingest quotas and server-side sampling (P2.5 B2).
--
-- The settings themselves live in the existing `projects.settings` jsonb under the key `ingest`
-- (absent = unlimited), so this migration only adds the drop rollup.
--
-- One row per (project, minute, kind, reason) in which the server dropped events. Rows exist only
-- for minutes with drops, and each server process adds its own deltas (`count = count + n`), so
-- the write volume is a few upserts per flush interval, never one per event.

CREATE TABLE ingest_drops (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  bucket      timestamptz NOT NULL,   -- start of the minute (server clock)
  kind        text NOT NULL,          -- event kind
  reason      text NOT NULL CHECK (reason IN ('quota_exceeded', 'sampled')),
  count       bigint NOT NULL CHECK (count > 0),
  PRIMARY KEY (project_id, bucket, kind, reason),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- retention sweeps by tenant + age
CREATE INDEX ingest_drops_tenant_bucket ON ingest_drops (tenant_id, bucket);

ALTER TABLE ingest_drops ENABLE ROW LEVEL SECURITY;
ALTER TABLE ingest_drops FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON ingest_drops USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON ingest_drops TO argus_app;
