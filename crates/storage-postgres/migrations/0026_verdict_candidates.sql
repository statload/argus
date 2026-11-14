-- Verdicts that later data must confirm (docs/adr/0030).
--
-- A release is judged after every burst of events for weeks, so one comparison is looked at
-- thousands of times on windows that overlap almost completely: at a level of 0.1 % per look,
-- 2.5 % of unchanged keys opened a false incident within 14 days in the simulation
-- (crates/domain/tests/repeated_looks.rs). A look that is not overwhelming therefore only makes
-- the key a CANDIDATE; the first evaluation that has enough data counted AFTER that look (sized by the
-- candidate's rate, `snapshot.need`) decides, once, whether the rise holds on that independent sample.
--
-- `kind` = a signal (`flow_failure`, `span_duration`, …) or `error` (an issue's escalation);
-- `key` = the signal key or the issue id. `snapshot` holds the cumulative counts (or duration
-- histograms) of the target and of the concurrent baseline at the candidate look: what was
-- counted after it is the current count minus the snapshot. `state` `rejected` keeps the key
-- quiet until `quiet_until`, so a window that stays significant on the same data cannot ask
-- again and again.

CREATE TABLE verdict_candidates (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  environment  text NOT NULL DEFAULT '',
  platform     text NOT NULL DEFAULT '',
  release      text NOT NULL,
  kind         text NOT NULL,
  key          text NOT NULL,
  state        text NOT NULL CHECK (state IN ('candidate', 'rejected')),
  since        timestamptz NOT NULL,
  quiet_until  timestamptz,
  snapshot     jsonb NOT NULL DEFAULT '{}',
  -- The candidate look's finding (p-value, rates); the confirmation's result once decided.
  evidence     jsonb NOT NULL DEFAULT '{}',
  updated_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, environment, platform, release, kind, key),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX verdict_candidates_retention ON verdict_candidates (tenant_id, updated_at);

ALTER TABLE verdict_candidates ENABLE ROW LEVEL SECURITY;
ALTER TABLE verdict_candidates FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON verdict_candidates
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON verdict_candidates TO argus_app;

-- Error verdicts (docs/adr/0030): an escalation or a new issue that the other releases of the
-- scope show at the same rate in the same period is `not_release_specific` (an outage, not this
-- release's change); a release whose event basis lost telemetry is `unreliable_coverage`.
ALTER TABLE release_issues DROP CONSTRAINT release_issues_verdict_check;
ALTER TABLE release_issues ADD CONSTRAINT release_issues_verdict_check
  CHECK (verdict IN ('introduced', 'regressed', 'escalated', 'first_seen_unconfirmed', 'present_before', 'not_release_specific'));
ALTER TABLE release_scopes DROP CONSTRAINT release_scopes_status_check;
ALTER TABLE release_scopes ADD CONSTRAINT release_scopes_status_check
  CHECK (status IN ('pending', 'insufficient_data', 'no_baseline', 'evaluated', 'unreliable_coverage'));
