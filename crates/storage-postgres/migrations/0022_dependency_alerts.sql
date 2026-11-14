-- Dependency alerts and the inspection view (P4 G10; docs/adr/0016 "Limits", the decision record of G10).
--
-- The daily baseline (`dependency_rollups`, migration 0017) cannot say "the error rate of the last
-- ten minutes". Three things are added:
--
--   dependency_windows : the same SDK call statistics (`argus.dependency.stats`), folded exactly
--       once per event in the same step as the daily rollup, into 5-minute buckets per project x
--       fingerprint x environment. Numbers only; kept about two days.
--
--   alert_rules trigger `dependency` : thresholds on a dependency's error rate and / or p95 over a
--       window of the newest buckets, with a minimum number of calls. The rule is evaluated by a
--       per-tenant singleton job (`evaluate_dependencies`) like the monitor evaluator.
--
--   dependency_alert_states, dependency_issues : what the evaluator last judged per rule x
--       fingerprint (firing / ok since when, with the numbers), and the ONE issue a fingerprint's
--       incidents are recorded on (opened, regressed on the next incident, resolved on recovery).

CREATE TABLE dependency_windows (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  fingerprint  text NOT NULL,
  -- '' when the reporting runtime sent no environment.
  environment  text NOT NULL DEFAULT '',
  -- 5-minute floor of the stats event's time (the client's clock, never later than receipt).
  bucket_start timestamptz NOT NULL,
  system       text NOT NULL,
  calls        bigint NOT NULL DEFAULT 0,
  errors       bigint NOT NULL DEFAULT 0,
  -- 16 counters, the histogram of migration 0017.
  buckets      bigint[] NOT NULL,
  updated_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, fingerprint, environment, bucket_start),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  CHECK (array_length(buckets, 1) = 16),
  CHECK (calls >= 0 AND errors >= 0 AND errors <= calls),
  CHECK (extract(epoch FROM bucket_start)::bigint % 300 = 0)
);
CREATE INDEX dependency_windows_recent ON dependency_windows (project_id, bucket_start);
CREATE INDEX dependency_windows_retention ON dependency_windows (bucket_start);

ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check CHECK (trigger IN ('new_issue', 'regression', 'monitor', 'dependency'));
ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_recovery_is_monitor;
ALTER TABLE alert_rules
  ADD COLUMN dep_error_rate  double precision,
  ADD COLUMN dep_p95_ms      double precision,
  ADD COLUMN dep_min_calls   int,
  ADD COLUMN dep_window_secs int,
  -- NULL: every system.
  ADD COLUMN dep_system      text,
  -- Only incidents have a recovery: a monitor's, a dependency's.
  ADD CONSTRAINT alert_rules_recovery_has_incident CHECK (NOT notify_recovery OR trigger IN ('monitor', 'dependency')),
  ADD CONSTRAINT alert_rules_dependency_fields CHECK (
    CASE WHEN trigger = 'dependency' THEN
      (dep_error_rate IS NOT NULL OR dep_p95_ms IS NOT NULL)
      AND (dep_error_rate IS NULL OR (dep_error_rate > 0 AND dep_error_rate <= 1))
      AND (dep_p95_ms IS NULL OR (dep_p95_ms > 0 AND dep_p95_ms <= 60000))
      AND dep_min_calls IS NOT NULL AND dep_min_calls BETWEEN 1 AND 1000000
      AND dep_window_secs IS NOT NULL AND dep_window_secs BETWEEN 300 AND 3600 AND dep_window_secs % 300 = 0
      AND (dep_system IS NULL OR dep_system IN ('postgresql', 'redis', 'http'))
    ELSE
      dep_error_rate IS NULL AND dep_p95_ms IS NULL AND dep_min_calls IS NULL AND dep_window_secs IS NULL AND dep_system IS NULL
    END);

CREATE TABLE dependency_issues (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  fingerprint text NOT NULL,
  issue_id    uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, fingerprint),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE dependency_alert_states (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  rule_id      uuid NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
  fingerprint  text NOT NULL,
  state        text NOT NULL CHECK (state IN ('firing', 'ok')),
  since        timestamptz NOT NULL,
  evaluated_at timestamptz NOT NULL,
  -- The numbers of the last judged window (calls, failed calls, rate, interpolated p95).
  calls        bigint NOT NULL,
  errors       bigint NOT NULL,
  error_rate   double precision,
  p95_ms       double precision,
  PRIMARY KEY (rule_id, fingerprint),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX dependency_alert_states_firing ON dependency_alert_states (project_id, fingerprint) WHERE state = 'firing';

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['dependency_windows', 'dependency_issues', 'dependency_alert_states'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO argus_app', t);
  END LOOP;
END $$;

-- At most one live dependency evaluator per tenant (the pattern of `jobs_monitor_evaluator`).
CREATE UNIQUE INDEX jobs_dependency_evaluator ON jobs (tenant_id) WHERE kind = 'evaluate_dependencies' AND state <> 'dead';
