-- Flood caps (G17, docs/adr/0034 §1): how many new issues and alerts the events of one hour may
-- cause, per subject and per project.
--
--   flood_windows : one row per project, UTC hour and subject ('' = the whole project). The
--                   counters are taken by a conditional increment (`… DO UPDATE … WHERE n < cap`),
--                   so several worker slots never pass a cap together; `*_tripped_at` and the cap
--                   then in force record when and at which value a cap held something back (the
--                   history is judged by the caps of that hour, not by today's settings). The
--                   project row's `alerted_at` makes the one `flood` alert of the hour exactly once.
--   error_events.flood_window : an error whose new fingerprint was held by a cap: stored and
--                   counted, no issue; it joins the issue its fingerprint opens later.
--   alert_deliveries trigger `flood` : the one message of an hour, like `test` without an issue.

CREATE TABLE flood_windows (
  tenant_id          uuid NOT NULL,
  project_id         uuid NOT NULL,
  window_start       timestamptz NOT NULL,
  subject_id         text NOT NULL DEFAULT '',
  new_issues         integer NOT NULL DEFAULT 0,
  alerts             integer NOT NULL DEFAULT 0,
  alerts_held        integer NOT NULL DEFAULT 0,
  issues_tripped_at  timestamptz,
  issue_cap          integer,
  alerts_tripped_at  timestamptz,
  alert_cap          integer,
  alerted_at         timestamptz,
  -- What the flood alert said (which cap, its value, the top subject).
  alert_detail       jsonb,
  PRIMARY KEY (project_id, window_start, subject_id),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX flood_windows_retention ON flood_windows (tenant_id, window_start);
CREATE INDEX flood_windows_subject ON flood_windows (project_id, subject_id) WHERE subject_id <> '';

ALTER TABLE flood_windows ENABLE ROW LEVEL SECURITY;
ALTER TABLE flood_windows FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON flood_windows
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON flood_windows TO argus_app;

ALTER TABLE error_events ADD COLUMN flood_window timestamptz;
CREATE INDEX error_events_flood ON error_events (project_id, flood_window, fingerprint) WHERE flood_window IS NOT NULL;

ALTER TABLE alert_deliveries DROP CONSTRAINT alert_deliveries_issue_unless_test;
ALTER TABLE alert_deliveries ADD CONSTRAINT alert_deliveries_issue_unless_test CHECK (issue_id IS NOT NULL OR trigger IN ('test', 'flood'));
