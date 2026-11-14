-- Noise and budget controls (docs/adr/0041): what a project owner can turn down without losing
-- anything silently, and the once-per-group guarantee of automatic triage.
--
--   issue_mutes          : a muted / snoozed issue (current state). Until a date, until it
--                          regresses, until N more people are affected — the first condition met
--                          lifts it (the worker records that moment). A muted issue only stops
--                          alerting: events, occurrences, people counts, release health,
--                          regressions and priority are untouched.
--   issue_sampling       : keep the first `keep_per_hour` error events of an issue per UTC hour
--                          whole; the rest keep only their occurrence row (`sampled`).
--   issue_sampled_hours  : per issue and hour, how many were kept whole and how many sampled.
--   issue_occurrences.sampled : the occurrence of an event whose full copy was not kept. Time,
--                          release, environment, session and subject stay, so every count is exact.
--   alert_rules.digest_minutes / quiet_hours : per rule delivery; held deliveries
--                          (`alert_deliveries.state = 'held'`, `held_until`) go out as one
--                          `digest` delivery per rule and window (`digest_id` links them).
--   event_budget_usage   : events a project stored per budget period (day / month, UTC), added
--                          by every server process like the drop counters.
--   ingest_drops.reason `budget` : events the project's event budget dropped.
--   noise_settings_history : every change of these controls and of the triage settings: who,
--                          when, previous and new value, why (`cause` user / automatic).
--   triage_runs.automatic_group : the fingerprint group (an issue and its grouping-v2 successors:
--                          `COALESCE(predecessor_id, id)`) of an automatic run; unique, so a group
--                          gets at most one automatic run ever. Manual runs carry NULL.

CREATE TABLE issue_mutes (
  tenant_id          uuid NOT NULL,
  project_id         uuid NOT NULL,
  issue_id           uuid PRIMARY KEY REFERENCES issues (id) ON DELETE CASCADE,
  until              timestamptz,
  until_regression   boolean NOT NULL DEFAULT false,
  until_more_people  integer CHECK (until_more_people BETWEEN 1 AND 10000000),
  -- People affected when the mute was set: `until_more_people` counts from here.
  people_at_mute     bigint NOT NULL DEFAULT 0,
  -- Free text, scrubbed and bounded by the server before it is stored.
  reason             text CHECK (length(reason) <= 200),
  muted_by           text NOT NULL,
  muted_at           timestamptz NOT NULL DEFAULT now(),
  CHECK (until IS NOT NULL OR until_regression OR until_more_people IS NOT NULL),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX issue_mutes_project ON issue_mutes (project_id);
CREATE INDEX issue_mutes_until ON issue_mutes (tenant_id, until) WHERE until IS NOT NULL;

CREATE TABLE issue_sampling (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  issue_id       uuid PRIMARY KEY REFERENCES issues (id) ON DELETE CASCADE,
  keep_per_hour  integer NOT NULL CHECK (keep_per_hour BETWEEN 1 AND 100000),
  set_by         text NOT NULL,
  set_at         timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX issue_sampling_project ON issue_sampling (project_id);

CREATE TABLE issue_sampled_hours (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  issue_id    uuid NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
  hour        timestamptz NOT NULL,
  kept        integer NOT NULL DEFAULT 0,
  sampled     bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (issue_id, hour),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX issue_sampled_hours_retention ON issue_sampled_hours (tenant_id, hour);
CREATE INDEX issue_sampled_hours_project ON issue_sampled_hours (project_id, hour) WHERE sampled > 0;

ALTER TABLE issue_occurrences ADD COLUMN sampled boolean NOT NULL DEFAULT false;

ALTER TABLE alert_rules
  ADD COLUMN digest_minutes integer CHECK (digest_minutes BETWEEN 5 AND 1440),
  -- {start: "HH:MM", end: "HH:MM", timezone: "<IANA>", urgent_bypass: bool}
  ADD COLUMN quiet_hours jsonb;

ALTER TABLE alert_deliveries
  ADD COLUMN held_until timestamptz,
  ADD COLUMN hold_reason text CHECK (hold_reason IN ('digest', 'quiet_hours')),
  ADD COLUMN digest_id uuid;
ALTER TABLE alert_deliveries DROP CONSTRAINT alert_deliveries_state_check;
ALTER TABLE alert_deliveries ADD CONSTRAINT alert_deliveries_state_check CHECK (state IN ('pending', 'sent', 'retry', 'dead', 'held', 'digested'));
ALTER TABLE alert_deliveries DROP CONSTRAINT alert_deliveries_issue_unless_test;
ALTER TABLE alert_deliveries ADD CONSTRAINT alert_deliveries_issue_unless_test
  CHECK (issue_id IS NOT NULL OR trigger IN ('test', 'flood', 'monitoring_unproven', 'digest'));
-- The rule triggers as every migration before this one left them: 0031 added monitoring_unproven, 0032 (outcome
-- expectations) redefined the list with outcome but without it. The last definition must name them all
-- (e2e alert_triggers.rs creates a rule of each kind on a fully migrated database).
ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check
  CHECK (trigger IN ('new_issue', 'regression', 'monitor', 'dependency', 'priority', 'outcome', 'monitoring_unproven'));
CREATE INDEX alert_deliveries_held ON alert_deliveries (tenant_id, held_until) WHERE state = 'held';

-- The end of the quiet window that contains `at` in `tz`, or NULL when `at` is outside it.
-- `start` > `end` wraps midnight (22:00 → 07:00). Local times that a DST change skips or repeats
-- resolve the way PostgreSQL's `AT TIME ZONE` resolves them.
CREATE FUNCTION argus_quiet_until(p_start time, p_end time, p_tz text, p_at timestamptz) RETURNS timestamptz
LANGUAGE sql STABLE AS $$
  SELECT CASE
    WHEN p_start = p_end THEN NULL
    WHEN p_start < p_end AND l::time >= p_start AND l::time < p_end THEN (l::date + p_end) AT TIME ZONE p_tz
    WHEN p_start > p_end AND l::time >= p_start THEN (l::date + 1 + p_end) AT TIME ZONE p_tz
    WHEN p_start > p_end AND l::time < p_end THEN (l::date + p_end) AT TIME ZONE p_tz
    ELSE NULL
  END
  FROM (SELECT p_at AT TIME ZONE p_tz AS l) s
$$;
GRANT EXECUTE ON FUNCTION argus_quiet_until(time, time, text, timestamptz) TO argus_app;

CREATE TABLE event_budget_usage (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  period        text NOT NULL CHECK (period IN ('day', 'month')),
  period_start  timestamptz NOT NULL,
  events        bigint NOT NULL DEFAULT 0 CHECK (events >= 0),
  PRIMARY KEY (project_id, period, period_start),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX event_budget_usage_retention ON event_budget_usage (tenant_id, period_start);

ALTER TABLE ingest_drops DROP CONSTRAINT ingest_drops_reason_check;
ALTER TABLE ingest_drops ADD CONSTRAINT ingest_drops_reason_check CHECK (reason IN ('quota_exceeded', 'sampled', 'budget'));

CREATE TABLE noise_settings_history (
  id          uuid PRIMARY KEY,
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  control     text NOT NULL CHECK (control IN ('issue_mute', 'issue_sampling', 'rule_delivery', 'event_budget', 'triage')),
  -- The issue or rule id; '' for project settings.
  target      text NOT NULL DEFAULT '',
  at          timestamptz NOT NULL DEFAULT clock_timestamp(),
  actor       text NOT NULL,
  cause       text NOT NULL CHECK (cause IN ('user', 'automatic')),
  previous    jsonb,
  value       jsonb,
  note        text,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX noise_settings_history_target ON noise_settings_history (project_id, control, target, at DESC);
CREATE INDEX noise_settings_history_retention ON noise_settings_history (tenant_id, at);

ALTER TABLE triage_runs ADD COLUMN automatic_group uuid;
-- Runs from before this migration: the first automatic run of each group holds its place, later
-- ones stay as they are (readable, not counted against the guarantee).
UPDATE triage_runs r SET automatic_group = g.grp
FROM (SELECT DISTINCT ON (COALESCE(i.predecessor_id, i.id)) t.id, COALESCE(i.predecessor_id, i.id) AS grp
      FROM triage_runs t JOIN issues i ON i.id = t.issue_id
      WHERE t.trigger <> 'manual'
      ORDER BY COALESCE(i.predecessor_id, i.id), t.created_at, t.id) g
WHERE r.id = g.id;
CREATE UNIQUE INDEX triage_runs_automatic_once ON triage_runs (project_id, automatic_group) WHERE automatic_group IS NOT NULL;

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['issue_mutes', 'issue_sampling', 'issue_sampled_hours', 'event_budget_usage', 'noise_settings_history'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;
GRANT SELECT, INSERT, UPDATE, DELETE ON issue_mutes, issue_sampling, issue_sampled_hours, event_budget_usage TO argus_app;
GRANT SELECT, INSERT, DELETE ON noise_settings_history TO argus_app;
