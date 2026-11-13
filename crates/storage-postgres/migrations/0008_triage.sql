-- Budgeted triage agent (P3 D3, docs/adr/0008).
--
-- Settings live in `projects.settings -> 'triage'` (absent = off), like the ingest settings.
-- Three tables carry the money and the audit trail:
--   triage_runs         : one row per requested run — why, what it cost, how it ended, the result.
--   triage_budget       : settled spend per project and calendar month (UTC).
--   triage_reservations : cost reserved for a model call that is in flight. A reservation is
--                         taken under the budget row's lock, so parallel workers cannot pass the
--                         cap together; it expires on its own if the worker dies before settling.
-- Money is in micro-USD (1e-6 USD): a cent is too coarse for one call of a small model.

CREATE TABLE triage_runs (
  id                     uuid PRIMARY KEY,
  tenant_id              uuid NOT NULL,
  project_id             uuid NOT NULL,
  -- NULL after the issue is gone: the cost row stays auditable.
  issue_id               uuid REFERENCES issues(id) ON DELETE SET NULL,
  trigger                text NOT NULL CHECK (trigger IN ('new_issue', 'regression', 'manual')),
  requested_by           text NOT NULL,
  state                  text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'finished')),
  outcome                text CHECK (outcome IN ('hypotheses', 'no_hypothesis', 'budget_exhausted', 'disabled', 'provider_unavailable',
                                                 'provider_error', 'refused', 'invalid_output', 'evidence_unavailable', 'interrupted')),
  -- Human-readable cause of every outcome that is not a result.
  reason                 text,
  provider               text,
  model                  text,
  prompt_version         int,
  rounds                 int NOT NULL DEFAULT 0,      -- model calls that were billed
  tool_calls             int NOT NULL DEFAULT 0,
  input_tokens           bigint NOT NULL DEFAULT 0,
  output_tokens          bigint NOT NULL DEFAULT 0,
  cache_creation_tokens  bigint NOT NULL DEFAULT 0,
  cache_read_tokens      bigint NOT NULL DEFAULT 0,
  cost_micro_usd         bigint NOT NULL DEFAULT 0 CHECK (cost_micro_usd >= 0),
  -- Versioned result document (`schema_version` inside). Cleared by retention and subject deletion.
  result                 jsonb,
  created_at             timestamptz NOT NULL DEFAULT now(),
  started_at             timestamptz,
  finished_at            timestamptz,
  duration_ms            bigint,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- One live run per issue: a burst of triggers cannot fan out into parallel paid runs.
CREATE UNIQUE INDEX triage_runs_active ON triage_runs (issue_id) WHERE state IN ('queued', 'running');
CREATE INDEX triage_runs_issue ON triage_runs (project_id, issue_id, created_at DESC);
CREATE INDEX triage_runs_retention ON triage_runs (tenant_id, created_at);

CREATE TABLE triage_budget (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  month            date NOT NULL,                     -- first day of the calendar month, UTC
  spent_micro_usd  bigint NOT NULL DEFAULT 0 CHECK (spent_micro_usd >= 0),
  model_calls      bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, month),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE triage_reservations (
  id                uuid PRIMARY KEY,
  tenant_id         uuid NOT NULL,
  project_id        uuid NOT NULL,
  month             date NOT NULL,
  run_id            uuid NOT NULL REFERENCES triage_runs(id) ON DELETE CASCADE,
  amount_micro_usd  bigint NOT NULL CHECK (amount_micro_usd > 0),
  created_at        timestamptz NOT NULL DEFAULT now(),
  expires_at        timestamptz NOT NULL,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX triage_reservations_open ON triage_reservations (project_id, month, expires_at);

DO $$
DECLARE
  t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['triage_runs', 'triage_budget', 'triage_reservations'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;
GRANT SELECT, INSERT, UPDATE, DELETE ON triage_runs, triage_budget, triage_reservations TO argus_app;
