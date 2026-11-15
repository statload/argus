-- Release monitoring proof (docs/adr/0038): every release × app proves that Argus receives and
-- understands its errors, or says which part is missing, since when, and what to do.
--
--   canaries            : a test error CI registers for one release (and platform). The server
--                         keeps only the token's SHA-256: the token itself travels in the app's
--                         error message. An error event is a canary only when it carries the token
--                         of a registered, unexpired canary of its project and release.
--   canary_arrivals     : the events ingest recognised as a canary (at most MAX_ARRIVALS each).
--   error_events.canary_id : set by ingest in the transaction that stores the event; the worker
--                         groups such an event into the project's canary issue of its platform and
--                         keeps it out of alerts, triage, priority, release health, flows and the
--                         flood caps.
--   issues.canary       : the canary issue (one per platform). Stored and visible, never alerting.
--   release_monitoring  : the check's state per release × environment × platform, with the time
--                         it reached it (`since`) and each part's own `since`, written by the
--                         worker. `kind_counts` are counted over non-overlapping windows
--                         (`counted_until`), so the expected-kinds gate sees independent data.
--   monitoring_runs     : one debounced evaluation job per project at a time (like
--                         priority_assessments).
--   alert_rules trigger `monitoring_unproven` and delivery trigger of the same name (no issue).

CREATE TABLE canaries (
  id            uuid PRIMARY KEY,
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  token_sha256  text NOT NULL,
  release       text NOT NULL,
  platform      text,
  environment   text,
  created_at    timestamptz NOT NULL DEFAULT now(),
  expires_at    timestamptz NOT NULL,
  -- Who registered it (`key:<id>` / `user:<email>`), for the audit of who can relabel errors.
  created_by    text NOT NULL,
  arrivals      integer NOT NULL DEFAULT 0,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  UNIQUE (project_id, token_sha256)
);
CREATE INDEX canaries_release ON canaries (project_id, release, created_at DESC);
CREATE INDEX canaries_retention ON canaries (tenant_id, expires_at);
ALTER TABLE canaries ENABLE ROW LEVEL SECURITY;
ALTER TABLE canaries FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON canaries
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON canaries TO argus_app;

CREATE TABLE canary_arrivals (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  canary_id     uuid NOT NULL REFERENCES canaries (id) ON DELETE CASCADE,
  event_id      uuid NOT NULL,
  received_at   timestamptz NOT NULL,
  platform      text,
  release       text,
  artifact_set_id text,
  PRIMARY KEY (canary_id, event_id)
);
CREATE INDEX canary_arrivals_event ON canary_arrivals (project_id, event_id);
ALTER TABLE canary_arrivals ENABLE ROW LEVEL SECURITY;
ALTER TABLE canary_arrivals FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON canary_arrivals
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON canary_arrivals TO argus_app;

ALTER TABLE error_events ADD COLUMN canary_id uuid;
CREATE INDEX error_events_canary ON error_events (project_id, canary_id) WHERE canary_id IS NOT NULL;
ALTER TABLE issues ADD COLUMN canary boolean NOT NULL DEFAULT false;

CREATE TABLE release_monitoring (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  environment    text NOT NULL DEFAULT '',
  platform       text NOT NULL DEFAULT '',
  release        text NOT NULL,
  state          text NOT NULL CHECK (state IN ('proven', 'partly', 'not_proven', 'no_traffic')),
  since          timestamptz NOT NULL,
  -- First sign that the release exists: its first event, its canary or its uploaded build.
  live_since     timestamptz NOT NULL,
  summary        text NOT NULL,
  -- [{id, status, since, reason, fix, evidence}]
  parts          jsonb NOT NULL DEFAULT '[]',
  -- Events of this release × app by kind, counted once each over the windows up to `counted_until`.
  kind_counts    jsonb NOT NULL DEFAULT '{}',
  counted_until  timestamptz,
  -- The expected-kinds gate (ADR 0030 §4 adapted): candidates {kind: {at, total}} awaiting data
  -- that arrived after them.
  gate           jsonb NOT NULL DEFAULT '{}',
  evaluated_at   timestamptz NOT NULL,
  -- The `monitoring_unproven` alert went out (once per release × app).
  alerted_at     timestamptz,
  PRIMARY KEY (project_id, environment, platform, release),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX release_monitoring_recent ON release_monitoring (project_id, live_since DESC);
CREATE INDEX release_monitoring_retention ON release_monitoring (tenant_id, evaluated_at);
ALTER TABLE release_monitoring ENABLE ROW LEVEL SECURITY;
ALTER TABLE release_monitoring FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON release_monitoring
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON release_monitoring TO argus_app;

CREATE TABLE monitoring_runs (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL PRIMARY KEY,
  queued_at    timestamptz,
  ran_at       timestamptz,
  last_run     jsonb NOT NULL DEFAULT '{}',
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
ALTER TABLE monitoring_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE monitoring_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON monitoring_runs
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON monitoring_runs TO argus_app;

ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check
  -- `outcome` (0032) too: a database that took 0032 first (it landed on main before this) may hold outcome rules, and
  -- the constraint is validated against the rows that exist.
  CHECK (trigger IN ('new_issue', 'regression', 'monitor', 'dependency', 'priority', 'outcome', 'monitoring_unproven'));
ALTER TABLE alert_deliveries DROP CONSTRAINT alert_deliveries_issue_unless_test;
ALTER TABLE alert_deliveries ADD CONSTRAINT alert_deliveries_issue_unless_test
  CHECK (issue_id IS NOT NULL OR trigger IN ('test', 'flood', 'monitoring_unproven'));
