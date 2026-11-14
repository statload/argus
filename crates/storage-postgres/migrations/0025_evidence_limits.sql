-- Data quality of inferences (P4 G12; docs/adr/0029).
--
--   ingest_settings_history : every version of a project's ingest settings (quotas, sample
--       rates) with the moment it was stored. Coverage judges whether server-side sampling
--       dropped events of a session with the rates in force while that session's events were
--       received, never with today's. One row per change; a few rows per project.
--       The rows that exist when this migration runs are the first version: what was in force
--       before them was not recorded, and answers say so.
--
--   causal_occurrences.trace_id / reexaminations / reexamine_queued : late evidence. An error
--       occurrence is examined once, some seconds after it is grouped (ADR 0011). A span of its
--       trace that arrives after that examination queues it again — at most
--       `MAX_REEXAMINATIONS` times, one pending job at a time, so a burst of late spans costs
--       one job and a hostile client cannot make one occurrence cost unbounded work. The trace
--       id is copied here so that the check a late span makes is one probe of a small index,
--       not a scan of a trace.

CREATE TABLE ingest_settings_history (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  valid_from  timestamptz NOT NULL DEFAULT clock_timestamp(),
  settings    jsonb NOT NULL,
  -- The first version of a project known to this table was not recorded when it took effect.
  bootstrap   boolean NOT NULL DEFAULT false,
  PRIMARY KEY (project_id, valid_from),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

INSERT INTO ingest_settings_history (tenant_id, project_id, valid_from, settings, bootstrap)
SELECT tenant_id, id, now(), settings -> 'ingest', true FROM projects
WHERE settings -> 'ingest' IS NOT NULL AND jsonb_typeof(settings -> 'ingest') = 'object';

ALTER TABLE causal_occurrences
  ADD COLUMN trace_id text,
  ADD COLUMN reexaminations int NOT NULL DEFAULT 0,
  ADD COLUMN reexamine_queued boolean NOT NULL DEFAULT false;
CREATE INDEX causal_occurrences_trace ON causal_occurrences (project_id, trace_id) WHERE trace_id IS NOT NULL;

ALTER TABLE ingest_settings_history ENABLE ROW LEVEL SECURITY;
ALTER TABLE ingest_settings_history FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON ingest_settings_history
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, DELETE ON ingest_settings_history TO argus_app;
