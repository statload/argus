-- ---------------------------------------------------------------------------------------------
-- Feature flag / experiment correlation (P3 F10; docs/adr/0015, docs/protocol/wire-v1.md §3.2).
--
-- SDKs report the flag evaluations a user has on error / crash events (the set in effect when the
-- error happened) and on `session.start` / `session.flags` (exposure). The question asked of this
-- data is "is this issue over-represented among the sessions that had variant V of flag K?", and
-- it must be answerable without reading event payloads:
--
--   occurrence_flags : the evaluations of one error occurrence. Keyed by event, like
--                      `issue_occurrences`, and joined to it for the issue — so regrouping,
--                      merging and un-assigning an occurrence need no bookkeeping here, and a
--                      distinct-session count never has to be decremented.
--   session_flags    : every (flag, variant) a session reported, and whether it DECLARED its
--                      flags in a session event. One row per session; the dedup that makes the
--                      rollup below exact under retries and reprocessing.
--   flag_exposure    : the denominator. Sessions per environment + release + day + flag +
--                      variant: all that reported the pair, and those of them that declared it.
--                      Only declared sessions are comparable with each other (a session that
--                      reports flags only when it fails says nothing about the ones that did not).
--
-- Flag keys and variants are application configuration; string variants were scrubbed at ingest.

CREATE TABLE occurrence_flags (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  event_id    uuid NOT NULL,
  -- { "flag key": "variant as text" } — booleans as true/false, numbers in decimal.
  flags       jsonb NOT NULL,
  PRIMARY KEY (project_id, event_id),
  -- Gone with the occurrence: retention, subject deletion, an occurrence demoted to an observation.
  FOREIGN KEY (project_id, event_id) REFERENCES issue_occurrences (project_id, event_id) ON DELETE CASCADE
);

CREATE TABLE session_flags (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  session_id    uuid NOT NULL,
  -- Scope the session's exposure was counted in ('' = the SDK sent none).
  environment   text NOT NULL DEFAULT '',
  release       text NOT NULL DEFAULT '',
  -- { "flag key": ["variant", …] }: every pair the session reported, bounded by the writer.
  flags         jsonb NOT NULL DEFAULT '{}',
  -- A session event (`session.start` / `session.flags`) carried flags.
  declared      boolean NOT NULL DEFAULT false,
  first_seen_at timestamptz NOT NULL,
  updated_at    timestamptz NOT NULL,
  PRIMARY KEY (project_id, session_id),
  -- Gone with the session summary: retention and subject deletion.
  FOREIGN KEY (project_id, session_id) REFERENCES sessions (project_id, session_id) ON DELETE CASCADE
);

CREATE TABLE flag_exposure (
  tenant_id         uuid NOT NULL,
  project_id        uuid NOT NULL,
  environment       text NOT NULL,
  release           text NOT NULL,
  -- UTC day (server receive time) on which the session was first seen with the pair.
  day               date NOT NULL,
  flag_key          text NOT NULL,
  variant           text NOT NULL,
  sessions          bigint NOT NULL DEFAULT 0,
  sessions_declared bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, environment, release, flag_key, variant, day),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX flag_exposure_retention ON flag_exposure (tenant_id, day);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['occurrence_flags', 'session_flags', 'flag_exposure'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE, DELETE ON occurrence_flags, session_flags, flag_exposure TO argus_app;
