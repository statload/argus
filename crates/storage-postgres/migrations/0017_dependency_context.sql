-- Dependency context (P3 F11; docs/adr/0016).
--
-- A dependency call (a PostgreSQL statement, a Redis command, an outgoing HTTP request) is an
-- ordinary event in `events`; nothing about ingest changes. Four things are added:
--
--   dependency_rollups : the baseline. SDKs count EVERY call per fingerprint into a fixed
--       duration histogram and send it once a minute (`argus.dependency.stats`); the worker
--       folds those into one row per project x fingerprint x release x day. The spans that are
--       stored are a biased sample (failed, slow, or around an error), so percentiles must not
--       come from them. Numbers only.
--
--   dependency_calls : what a fingerprint is (system, operation, target, statement shape), as
--       last seen on a stored call. The shape is literal-free by construction in the SDK and
--       checked again before it is written here.
--
--   dependency_examinations, dependency_occurrences : what the worker found when it examined
--       an error occurrence (the same job that stores causal links): that it looked, the queue
--       attempt the error happened in, and each failed or slow dependency call on the proven
--       causal path of the error or merely in its trace. "9 of 10 occurrences follow a 57014 on
--       SELECT ... FROM offers" is a count over these rows by issue; raw events are not read
--       for it. Kept exactly as long as the error events.

CREATE TABLE dependency_rollups (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  fingerprint  text NOT NULL,
  -- '' when the reporting runtime sent no release.
  release      text NOT NULL DEFAULT '',
  day          date NOT NULL,
  system       text NOT NULL,
  calls        bigint NOT NULL DEFAULT 0,
  errors       bigint NOT NULL DEFAULT 0,
  -- 16 counters: calls per duration bucket (upper bounds in argus_server::dependencies::model).
  buckets      bigint[] NOT NULL,
  updated_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, fingerprint, release, day),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  CHECK (array_length(buckets, 1) = 16)
);
CREATE INDEX dependency_rollups_day ON dependency_rollups (day);

CREATE TABLE dependency_calls (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  fingerprint   text NOT NULL,
  system        text NOT NULL,
  operation     text,
  target        text,
  shape         text,
  first_seen_at timestamptz NOT NULL DEFAULT now(),
  last_seen_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, fingerprint),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX dependency_calls_seen ON dependency_calls (last_seen_at);

CREATE TABLE dependency_examinations (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  event_id         uuid NOT NULL,
  issue_id         uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  -- Receive time of the error event: these rows are kept exactly as long as the error.
  received_at      timestamptz NOT NULL,
  examined_at      timestamptz NOT NULL DEFAULT now(),
  -- The queue job attempt the error was reported in, if any (BullMQ integration).
  queue            text,
  attempt          int,
  max_attempts     int,
  -- 'exhausted' | 'will_retry' | NULL (not a job attempt); and what says so.
  attempt_outcome  text CHECK (attempt_outcome IN ('exhausted', 'will_retry')),
  attempt_basis    text,
  stalled_count    int,
  backoff_delay_ms bigint,
  backoff_type     text,
  PRIMARY KEY (project_id, event_id),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX dependency_examinations_issue ON dependency_examinations (tenant_id, project_id, issue_id);
CREATE INDEX dependency_examinations_received ON dependency_examinations (received_at);

CREATE TABLE dependency_occurrences (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  -- The error occurrence, and the dependency call found for it.
  event_id       uuid NOT NULL,
  span_event_id  uuid NOT NULL,
  issue_id       uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  fingerprint    text NOT NULL,
  -- 'causal_path': the call is a failure upstream of the error in the causal order (or the
  -- span the error was recorded in). 'same_trace': it merely shares the trace.
  relation       text NOT NULL CHECK (relation IN ('causal_path', 'same_trace')),
  -- Strength of the path (weakest edge) and the rule of that edge; NULL for 'same_trace'.
  strength       text CHECK (strength IN ('proven', 'inferred')),
  rule           text,
  failed         boolean NOT NULL,
  slow           boolean NOT NULL,
  -- '57014 query_canceled', 'timeout', 'http_5xx', ... (a class, never a message).
  error_class    text,
  duration_ms    double precision,
  release        text,
  received_at    timestamptz NOT NULL,
  observed_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, event_id, span_event_id),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  CHECK ((relation = 'causal_path') = (strength IS NOT NULL))
);
CREATE INDEX dependency_occurrences_issue ON dependency_occurrences (tenant_id, project_id, issue_id, observed_at DESC);
CREATE INDEX dependency_occurrences_received ON dependency_occurrences (received_at);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['dependency_rollups', 'dependency_calls', 'dependency_examinations', 'dependency_occurrences'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO argus_app', t);
  END LOOP;
END $$;
