-- Release regression detection, impact analysis and fix verification (P3 D1/D2/D5, docs/adr/0007).
--
-- Two small rollups carry everything the verdicts need, so nothing scans `events` or the
-- occurrence ledger per event:
--   release_scopes : one row per release in one environment + platform — its place in the
--                    release order (first seen), its traffic, and the persisted summary.
--   release_issues : one row per issue seen in such a release — exact counts and the verdict.

-- '' stands for "not reported": a nullable column cannot be part of the primary key.
CREATE TABLE release_scopes (
  tenant_id         uuid NOT NULL,
  project_id        uuid NOT NULL,
  environment       text NOT NULL DEFAULT '',
  platform          text NOT NULL DEFAULT '',
  release           text NOT NULL,
  -- Server receive time of the first event: the release order of the scope. Not semver:
  -- release strings are free-form client claims, and deploy order is what "previous" means.
  first_seen_at     timestamptz NOT NULL,
  last_seen_at      timestamptz NOT NULL,
  -- Sessions first attributed to this release (worker, once per session).
  sessions          bigint NOT NULL DEFAULT 0,
  -- Stored telemetry events that are not error / crash / health (ingest, once per batch):
  -- the denominator for scopes without sessions.
  events            bigint NOT NULL DEFAULT 0,
  -- When an `evaluate_release` job was queued for this row; cleared when the job starts.
  -- A timestamp, not a flag: a job that was lost is replaced after a while instead of never.
  eval_queued_at    timestamptz,
  evaluated_at      timestamptz,
  status            text NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending', 'insufficient_data', 'no_baseline', 'evaluated')),
  basis             text CHECK (basis IN ('sessions', 'events')),
  baseline_release  text,
  -- Counts per verdict and the exposures the last evaluation used.
  summary           jsonb NOT NULL DEFAULT '{}',
  PRIMARY KEY (project_id, environment, platform, release),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX release_scopes_order ON release_scopes (project_id, environment, platform, first_seen_at DESC);
CREATE INDEX release_scopes_release ON release_scopes (project_id, release);
CREATE INDEX release_scopes_retention ON release_scopes (tenant_id, last_seen_at);

CREATE TABLE release_issues (
  tenant_id          uuid NOT NULL,
  project_id         uuid NOT NULL,
  environment        text NOT NULL DEFAULT '',
  platform           text NOT NULL DEFAULT '',
  release            text NOT NULL,
  issue_id           uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  -- Exact: maintained with the occurrence ledger, including moves between issues.
  occurrences        bigint NOT NULL DEFAULT 0,
  -- Distinct sessions with an occurrence of the issue (first release that showed it).
  sessions           bigint NOT NULL DEFAULT 0,
  first_seen_at      timestamptz NOT NULL,
  last_seen_at       timestamptz NOT NULL,
  -- NULL: not evaluated (yet, or the release lacks the volume for a verdict).
  verdict            text CHECK (verdict IN ('introduced', 'regressed', 'escalated', 'first_seen_unconfirmed', 'present_before')),
  verdict_at         timestamptz,
  evidence           jsonb,
  -- The resolved → regressed transition happened on an occurrence of this release.
  regressed_at       timestamptz,
  regressed_event_id uuid,
  fixed_in_release   text,
  fix_resolved_at    timestamptz,
  -- An alert for this verdict went through the rules once; never again for this row.
  alerted_at         timestamptz,
  PRIMARY KEY (project_id, environment, platform, release, issue_id)
);
CREATE INDEX release_issues_issue ON release_issues (project_id, issue_id);
CREATE INDEX release_issues_retention ON release_issues (tenant_id, last_seen_at);

-- The ledger keeps what the rollups and the impact queries need to stay exact:
-- the platform (third part of the scope) and the business operation the error happened in.
ALTER TABLE issue_occurrences ADD COLUMN platform text, ADD COLUMN operation_id uuid;
-- "Is this the first occurrence of the issue in this session?" and distinct-session counts.
CREATE INDEX issue_occurrences_issue_session ON issue_occurrences (project_id, issue_id, session_id) WHERE session_id IS NOT NULL;

-- Snapshot taken when an issue is resolved: the pre-fix rate and the traffic counter the
-- fixed release (and later ones) start from. NULL: resolved without one (not tracked).
ALTER TABLE issues ADD COLUMN fix_baseline jsonb;

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['release_scopes', 'release_issues'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE, DELETE ON release_scopes, release_issues TO argus_app;

-- Backfill from what is still retained, so the first release after this migration is compared
-- against real history instead of an empty baseline. FORCE RLS binds the table owner too:
-- bind each tenant in turn rather than lifting the policies.
DO $$
DECLARE t uuid;
BEGIN
  FOR t IN SELECT id FROM tenants LOOP
    PERFORM set_config('app.tenant_id', t::text, true);

    UPDATE issue_occurrences o
    SET platform = e.platform,
        operation_id = CASE WHEN e.payload ->> 'operation_id' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                            THEN (e.payload ->> 'operation_id')::uuid END
    FROM error_events e
    WHERE e.project_id = o.project_id AND e.event_id = o.event_id;

    INSERT INTO release_scopes (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at, events)
    SELECT e.tenant_id, e.project_id, COALESCE(e.environment, ''), COALESCE(e.platform, ''), e.release,
           min(e.received_at), max(e.received_at), count(*) FILTER (WHERE e.kind NOT IN ('error', 'crash', 'health'))
    FROM events e
    WHERE e.release IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5;

    INSERT INTO release_scopes AS rs (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at, sessions)
    SELECT s.tenant_id, s.project_id, COALESCE(s.environment, ''), COALESCE(s.platform, ''), s.release,
           min(s.last_seen_at), max(s.last_seen_at), count(*)
    FROM sessions s
    WHERE s.release IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5
    ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
      sessions = EXCLUDED.sessions,
      first_seen_at = LEAST(rs.first_seen_at, EXCLUDED.first_seen_at),
      last_seen_at = GREATEST(rs.last_seen_at, EXCLUDED.last_seen_at);

    INSERT INTO release_issues (tenant_id, project_id, environment, platform, release, issue_id, occurrences, sessions, first_seen_at, last_seen_at)
    SELECT o.tenant_id, o.project_id, COALESCE(o.environment, ''), COALESCE(o.platform, ''), o.release, o.issue_id,
           count(*), count(DISTINCT o.session_id), min(o.received_at), max(o.received_at)
    FROM issue_occurrences o
    WHERE o.release IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5, 6;

    -- Releases whose timeline already expired but whose errors are still retained.
    INSERT INTO release_scopes (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at)
    SELECT ri.tenant_id, ri.project_id, ri.environment, ri.platform, ri.release, min(ri.first_seen_at), max(ri.last_seen_at)
    FROM release_issues ri
    GROUP BY 1, 2, 3, 4, 5
    ON CONFLICT (project_id, environment, platform, release) DO NOTHING;

    -- Retained rows only reach back as far as retention; the project-wide first sighting of
    -- the release keeps the historical order (approximation: it is not per environment).
    UPDATE release_scopes rs
    SET first_seen_at = LEAST(rs.first_seen_at, r.first_seen_at)
    FROM releases r
    WHERE r.project_id = rs.project_id AND r.release = rs.release;
  END LOOP;
END $$;
