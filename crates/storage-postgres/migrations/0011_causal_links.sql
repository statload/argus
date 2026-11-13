-- Causal graph (P3 F1; docs/adr/0011).
--
-- The graph of one investigation is computed on demand from `events` through the existing
-- trace / operation / request / session indexes. Two things it needs are added here:
--
--   events_capture, events_digest : the two join keys that live in the payload. A capture id
--       joins the reports of one thrown error; a digest joins a server-side error to the
--       client that saw it. Partial expression indexes: only events that carry the key pay.
--       `left(.., 128)` keeps a hostile attribute value from exceeding the index row size.
--
--   causal_occurrences, causal_links : what the worker found when it examined an error
--       occurrence — that it was examined, and each error-to-error link it took part in.
--       Ids and rule names only, no captured text. "Issue A is usually a consequence of
--       issue B (n of m occurrences)" is a count over these rows by issue; raw events are not
--       read for it. One link row per (effect event, cause event), so re-running the job for
--       an event rewrites its rows instead of counting it twice.

CREATE INDEX events_capture ON events (tenant_id, project_id,
    (left(COALESCE(payload #>> '{exception,capture_id}', payload #>> '{attributes,capture_id}'), 128)))
  WHERE COALESCE(payload #>> '{exception,capture_id}', payload #>> '{attributes,capture_id}') IS NOT NULL;

CREATE INDEX events_digest ON events (tenant_id, project_id, (left(payload #>> '{attributes,digest}', 128)), received_at)
  WHERE payload #>> '{attributes,digest}' IS NOT NULL;

CREATE TABLE causal_occurrences (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  event_id     uuid NOT NULL,
  issue_id     uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  -- Receive time of the error event: these rows are kept exactly as long as the error.
  received_at  timestamptz NOT NULL,
  examined_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, event_id),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX causal_occurrences_issue ON causal_occurrences (tenant_id, project_id, issue_id);
CREATE INDEX causal_occurrences_received ON causal_occurrences (received_at);

CREATE TABLE causal_links (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  cause_event_id   uuid NOT NULL,
  effect_event_id  uuid NOT NULL,
  cause_issue_id   uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  effect_issue_id  uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  -- Strength of the weakest edge on the path, and the rule that edge came from
  -- (crates/server/src/causal/rules.rs). Correlation is never stored.
  strength         text NOT NULL CHECK (strength IN ('proven', 'inferred')),
  rule             text NOT NULL,
  -- Failure units without an error event between the two (a failed span, a failed request).
  distance         int NOT NULL DEFAULT 0,
  -- Receive time of the later of the two error events (retention).
  received_at      timestamptz NOT NULL,
  observed_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, effect_event_id, cause_event_id),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX causal_links_effect ON causal_links (tenant_id, project_id, effect_issue_id, observed_at DESC);
CREATE INDEX causal_links_cause ON causal_links (tenant_id, project_id, cause_issue_id, observed_at DESC);
CREATE INDEX causal_links_cause_event ON causal_links (project_id, cause_event_id);
CREATE INDEX causal_links_received ON causal_links (received_at);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['causal_occurrences', 'causal_links'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO argus_app', t);
  END LOOP;
END $$;
