-- Scheduled-job monitors (P2.5 C2, docs/adr/0006).
-- One row per (project, slug): the schedule, and the ONE run currently expected. Check-ins are
-- ordinary events (`health` / `argus.monitor.checkin`); nothing here duplicates them.

CREATE TABLE monitors (
  id                   uuid PRIMARY KEY,
  tenant_id            uuid NOT NULL,
  project_id           uuid NOT NULL,
  slug                 text NOT NULL CHECK (slug ~ '^[a-z0-9][a-z0-9._-]{0,99}$'),
  -- schedule: cron + IANA zone, or a fixed interval
  cron                 text,
  timezone             text,
  every_seconds        int,
  grace_seconds        int NOT NULL DEFAULT 60 CHECK (grace_seconds BETWEEN 0 AND 86400),
  max_runtime_seconds  int NOT NULL DEFAULT 1800 CHECK (max_runtime_seconds BETWEEN 1 AND 604800),
  enabled              boolean NOT NULL DEFAULT true,
  status               text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ok', 'missed', 'timed_out', 'failed')),
  status_changed_at    timestamptz NOT NULL DEFAULT now(),
  -- earliest scheduled run not yet accounted for; missed once grace_seconds pass without a check-in
  next_expected_at     timestamptz NOT NULL,
  -- the run in flight: an in_progress check-in without its final one
  in_progress_since    timestamptz,
  in_progress_id       text,
  last_checkin_at      timestamptz,
  last_checkin_status  text,
  last_duration_ms     double precision,
  last_completed_id    text,
  environment          text,                    -- of the last check-in; matched by alert rules
  -- the monitor's single alertable signal: opened on failure, resolved on recovery
  issue_id             uuid REFERENCES issues(id) ON DELETE SET NULL,
  created_by           text NOT NULL,
  created_at           timestamptz NOT NULL DEFAULT now(),
  updated_at           timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  UNIQUE (project_id, slug),
  CHECK ((cron IS NOT NULL AND timezone IS NOT NULL AND every_seconds IS NULL)
      OR (cron IS NULL AND timezone IS NULL AND every_seconds BETWEEN 1 AND 31622400))
);
CREATE INDEX monitors_due ON monitors (tenant_id, next_expected_at) WHERE enabled;

ALTER TABLE monitors ENABLE ROW LEVEL SECURITY;
ALTER TABLE monitors FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON monitors USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON monitors TO argus_app;

-- Monitor incidents go out through the existing rules/deliveries; `monitor` is the trigger for
-- rules that want every incident of a scheduled job (not only its first, as `new_issue` would).
ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check CHECK (trigger IN ('new_issue', 'regression', 'monitor'));

-- At most one live evaluation job per tenant: two workers can never evaluate the same tenant's
-- monitors at once, and re-arming the job is a plain INSERT … ON CONFLICT DO NOTHING.
CREATE UNIQUE INDEX jobs_monitor_evaluator ON jobs (tenant_id) WHERE kind = 'evaluate_monitors' AND state <> 'dead';
