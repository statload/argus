-- Business flows and regression signals beyond error counts (P3 F4/F5, docs/adr/0013).
--
-- A flow is an operation name; one run is the `domain` events of one `operation_id` on one
-- platform. The worker folds every such event into these rollups as it processes it, so no
-- read and no verdict ever scans `events`:
--
--   flows            : registry, one row per flow of a project — its timeout and whether the
--                      app marked it critical.
--   flow_runs        : one row per run — its state, where it stopped, when it is due to count
--                      as abandoned. The only table here that grows with traffic; kept as long
--                      as the occurrence ledger it is joined with.
--   flow_actors      : per release scope and flow, how many runs of each outcome one session /
--                      one subject has. Makes "distinct sessions that failed" exact and O(1)
--                      per event: a counter moving 0 → 1 is a new distinct actor.
--   flow_buckets     : release scope × flow × hour — runs and distinct actors per outcome,
--                      the error-code split and the duration histogram of completed runs.
--   perf_buckets     : release scope × signal × key (route, screen) × hour — a duration
--                      histogram for backend routes, web vitals and mobile vitals.
--   release_traffic  : release scope × hour — new sessions and stored events: adoption.
--   release_signals  : the verdict of one signal key in one release (as `release_issues` is
--                      for an error issue), with the once-only alert guard.
--   signal_issues    : the ONE issue of a signal key in an environment + platform.
--   release_signal_scopes : per release scope, the persisted summary of the last evaluation.
--
-- '' stands for "not reported" in environment / platform / release, as in `release_scopes`.

CREATE TABLE flows (
  tenant_id             uuid NOT NULL,
  project_id            uuid NOT NULL,
  -- '' is the overflow row: events of flows beyond the per-project limit are counted there.
  name                  text NOT NULL,
  -- The app declared it critical on at least one run (startOperation(.., { critical: true })).
  critical              boolean NOT NULL DEFAULT false,
  -- Abandonment timeout set by a project admin; NULL = derived from the flow's own durations.
  timeout_secs          int CHECK (timeout_secs BETWEEN 1 AND 86400),
  derived_timeout_secs  int,
  derived_at            timestamptz,
  overflow_events       bigint NOT NULL DEFAULT 0,
  first_seen_at         timestamptz NOT NULL,
  last_seen_at          timestamptz NOT NULL,
  PRIMARY KEY (project_id, name),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE flow_runs (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  operation_id     uuid NOT NULL,
  -- Part of the key: a backend that echoes the client's operation id reports its own run.
  platform         text NOT NULL DEFAULT '',
  -- NULL until an event that names the flow arrives (a step can be processed first).
  flow             text,
  environment      text NOT NULL DEFAULT '',
  release          text NOT NULL DEFAULT '',
  session_id       uuid,
  subject_id       text,
  critical         boolean NOT NULL DEFAULT false,
  outcome          text NOT NULL DEFAULT 'open' CHECK (outcome IN ('open', 'completed', 'failed', 'cancelled', 'abandoned')),
  -- Its start is in the rollups (by its `.started` event, or implied by a result).
  counted          boolean NOT NULL DEFAULT false,
  start_seen       boolean NOT NULL DEFAULT false,
  -- The result arrived after the run had been counted abandoned.
  late             boolean NOT NULL DEFAULT false,
  error_code       text,
  duration_ms      double precision,
  -- Client clock: when the run started (its start event, or result − duration).
  started_at       timestamptz,
  -- Server clock: receive time of the first event of the run. Retention and the hour bucket.
  received_at      timestamptz NOT NULL,
  bucket_at        timestamptz,
  -- Server clock: when an open run becomes abandoned.
  deadline_at      timestamptz,
  finished_at      timestamptz,
  -- The last step event inside the operation (op.track): where the user stopped.
  last_step        text,
  -- Client clock and the SDK's per-runtime sequence: steps of one run come from one runtime,
  -- so the pair orders them even within one millisecond.
  last_step_at     timestamptz,
  last_step_seq    bigint,
  steps            int NOT NULL DEFAULT 0,
  start_event_id   uuid,
  result_event_id  uuid,
  -- Result-shaped events of another flow name seen before the run's `.started` (at most 4):
  -- a step named like a result, or the operation's own result — the start decides which.
  pending_results  jsonb NOT NULL DEFAULT '[]',
  -- An event of the run carried `attributes.operation_event` (wire-v1 "Operations"): the SDK
  -- marks the run's own start and result, so every unmarked event of the run is a step, whatever
  -- its name. False for older SDKs: their result-shaped names follow the naming rule above.
  marked           boolean NOT NULL DEFAULT false,
  -- Server clock: last write of the run. The rollup repair (`flows::heal`) only recomputes the
  -- buckets of runs that have been quiet for a while, so it never races a delta still in flight.
  updated_at       timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (project_id, operation_id, platform),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- The sweeper: open runs past their deadline, oldest first.
CREATE INDEX flow_runs_due ON flow_runs (tenant_id, deadline_at) WHERE outcome = 'open' AND counted;
-- Stuck runs of a flow, newest first.
CREATE INDEX flow_runs_flow ON flow_runs (project_id, flow, received_at DESC) WHERE flow IS NOT NULL;
CREATE INDEX flow_runs_session ON flow_runs (project_id, session_id) WHERE session_id IS NOT NULL;
CREATE INDEX flow_runs_subject ON flow_runs (project_id, subject_id) WHERE subject_id IS NOT NULL;
CREATE INDEX flow_runs_retention ON flow_runs (tenant_id, received_at);

CREATE TABLE flow_actors (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  environment   text NOT NULL DEFAULT '',
  platform      text NOT NULL DEFAULT '',
  release       text NOT NULL DEFAULT '',
  flow          text NOT NULL,
  kind          text NOT NULL CHECK (kind IN ('session', 'subject')),
  actor         text NOT NULL,
  started       int NOT NULL DEFAULT 0,
  completed     int NOT NULL DEFAULT 0,
  failed        int NOT NULL DEFAULT 0,
  cancelled     int NOT NULL DEFAULT 0,
  abandoned     int NOT NULL DEFAULT 0,
  last_seen_at  timestamptz NOT NULL,
  PRIMARY KEY (project_id, environment, platform, release, flow, kind, actor),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX flow_actors_actor ON flow_actors (project_id, kind, actor);
CREATE INDEX flow_actors_retention ON flow_actors (tenant_id, last_seen_at);

CREATE TABLE flow_buckets (
  tenant_id           uuid NOT NULL,
  project_id          uuid NOT NULL,
  environment         text NOT NULL DEFAULT '',
  platform            text NOT NULL DEFAULT '',
  release             text NOT NULL DEFAULT '',
  flow                text NOT NULL,
  -- Start of the hour (server clock) in which the run's first event was received. A run's
  -- later transitions (result, abandonment, late result) are written to the same bucket.
  bucket_at           timestamptz NOT NULL,
  -- Runs.
  started             bigint NOT NULL DEFAULT 0,
  completed           bigint NOT NULL DEFAULT 0,
  failed              bigint NOT NULL DEFAULT 0,
  cancelled           bigint NOT NULL DEFAULT 0,
  abandoned           bigint NOT NULL DEFAULT 0,
  implied_starts      bigint NOT NULL DEFAULT 0,
  late_results        bigint NOT NULL DEFAULT 0,
  -- Sessions / subjects that reached the outcome for the first time in this release scope,
  -- counted in the bucket of the run that got them there: summing buckets of a release never
  -- counts one session twice. "settled" = has at least one run with a final outcome.
  sessions_started    bigint NOT NULL DEFAULT 0,
  sessions_settled    bigint NOT NULL DEFAULT 0,
  sessions_completed  bigint NOT NULL DEFAULT 0,
  sessions_failed     bigint NOT NULL DEFAULT 0,
  sessions_cancelled  bigint NOT NULL DEFAULT 0,
  sessions_abandoned  bigint NOT NULL DEFAULT 0,
  subjects_started    bigint NOT NULL DEFAULT 0,
  subjects_settled    bigint NOT NULL DEFAULT 0,
  subjects_completed  bigint NOT NULL DEFAULT 0,
  subjects_failed     bigint NOT NULL DEFAULT 0,
  subjects_cancelled  bigint NOT NULL DEFAULT 0,
  subjects_abandoned  bigint NOT NULL DEFAULT 0,
  -- error_code → failed runs ('' = none given); at most 20 codes, the rest under '(other)'.
  failed_codes        jsonb NOT NULL DEFAULT '{}',
  -- Completed runs: histogram bucket → count (crates/domain/src/flow.rs), and the sum in ms.
  duration_hist       jsonb NOT NULL DEFAULT '{}',
  duration_sum_ms     double precision NOT NULL DEFAULT 0,
  -- Hours this row covers from `bucket_at`: 1 for an hour bucket; up to 24 once the maintenance
  -- job compacted the hours of a closed day (split where a release of the scope appeared, so
  -- every window an evaluation reads still begins and ends on a row boundary).
  hours               smallint NOT NULL DEFAULT 1 CHECK (hours BETWEEN 1 AND 24),
  PRIMARY KEY (project_id, environment, platform, release, flow, bucket_at),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX flow_buckets_flow ON flow_buckets (project_id, flow, bucket_at DESC);
CREATE INDEX flow_buckets_retention ON flow_buckets (tenant_id, bucket_at);

CREATE TABLE perf_buckets (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  signal       text NOT NULL CHECK (signal IN ('span_duration', 'web_lcp', 'web_inp', 'web_cls', 'mobile_cold_start', 'mobile_transition')),
  environment  text NOT NULL DEFAULT '',
  platform     text NOT NULL DEFAULT '',
  release      text NOT NULL DEFAULT '',
  bucket_at    timestamptz NOT NULL,
  -- Route, screen, or '(app)'. At most 100 per scope and hour; the rest under '(other)'.
  key          text NOT NULL,
  samples      bigint NOT NULL DEFAULT 0,
  sum          double precision NOT NULL DEFAULT 0,
  hist         jsonb NOT NULL DEFAULT '{}',
  -- As `flow_buckets.hours`.
  hours        smallint NOT NULL DEFAULT 1 CHECK (hours BETWEEN 1 AND 24),
  PRIMARY KEY (project_id, signal, environment, platform, release, bucket_at, key),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX perf_buckets_retention ON perf_buckets (tenant_id, bucket_at);

CREATE TABLE release_traffic (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  environment  text NOT NULL DEFAULT '',
  platform     text NOT NULL DEFAULT '',
  bucket_at    timestamptz NOT NULL,
  release      text NOT NULL,
  -- Sessions first attributed to the release in this hour (worker, once per session).
  sessions     bigint NOT NULL DEFAULT 0,
  -- Stored non-error telemetry events (ingest, with the `release_scopes` write).
  events       bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, environment, platform, bucket_at, release),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX release_traffic_retention ON release_traffic (tenant_id, bucket_at);

CREATE TABLE signal_issues (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  environment   text NOT NULL DEFAULT '',
  platform      text NOT NULL DEFAULT '',
  signal        text NOT NULL,
  key           text NOT NULL,
  issue_id      uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  state         text NOT NULL CHECK (state IN ('open', 'recovered')),
  -- The newest release in which the signal is (was) regressed.
  release       text NOT NULL,
  incidents     int NOT NULL DEFAULT 1,
  opened_at     timestamptz NOT NULL,
  recovered_at  timestamptz,
  updated_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, environment, platform, signal, key),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX signal_issues_issue ON signal_issues (issue_id);

CREATE TABLE release_signals (
  tenant_id       uuid NOT NULL,
  project_id      uuid NOT NULL,
  environment     text NOT NULL DEFAULT '',
  platform        text NOT NULL DEFAULT '',
  release         text NOT NULL,
  signal          text NOT NULL,
  key             text NOT NULL,
  -- Rows exist only for keys that are or were regressed in the release.
  verdict         text NOT NULL CHECK (verdict IN ('regressed', 'recovered', 'superseded')),
  verdict_at      timestamptz NOT NULL DEFAULT now(),
  regressed_at    timestamptz NOT NULL DEFAULT now(),
  recovered_at    timestamptz,
  -- A later release in which the signal was back at its baseline.
  superseded_by   text,
  evidence        jsonb NOT NULL DEFAULT '{}',
  issue_id        uuid REFERENCES issues(id) ON DELETE SET NULL,
  -- The `regression` rules were asked once for the current incident; cleared on recovery.
  alerted_at      timestamptz,
  alerts          int NOT NULL DEFAULT 0,
  updated_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, environment, platform, release, signal, key),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX release_signals_release ON release_signals (project_id, release);
CREATE INDEX release_signals_issue ON release_signals (issue_id) WHERE issue_id IS NOT NULL;
CREATE INDEX release_signals_retention ON release_signals (tenant_id, updated_at);

CREATE TABLE release_signal_scopes (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  environment   text NOT NULL DEFAULT '',
  platform      text NOT NULL DEFAULT '',
  release       text NOT NULL,
  evaluated_at  timestamptz NOT NULL,
  -- A deferred evaluation is queued (the scope was evaluated too recently to do it again now).
  queued_at     timestamptz,
  -- Adoption at the evaluation, counts per signal and status, what was skipped.
  summary       jsonb NOT NULL DEFAULT '{}',
  PRIMARY KEY (project_id, environment, platform, release),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX release_signal_scopes_retention ON release_signal_scopes (tenant_id, evaluated_at);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['flows', 'flow_runs', 'flow_actors', 'flow_buckets', 'perf_buckets', 'release_traffic',
                           'signal_issues', 'release_signals', 'release_signal_scopes'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO argus_app', t);
  END LOOP;
END $$;

-- At most one live sweeper per tenant (the pattern of `jobs_monitor_evaluator`): it marks open
-- runs abandoned when their deadline passes and re-queues itself while any run is open.
CREATE UNIQUE INDEX jobs_flow_sweeper ON jobs (tenant_id) WHERE kind = 'sweep_flows' AND state <> 'dead';

-- `counters[key] += delta` for every key of `deltas`, on a jsonb object of counters (histogram
-- buckets, error codes). Signed and never clamped: rollup deltas are folded in memory per worker
-- process and written in batches (docs/adr/0013), so a take-back can reach a row before the
-- addition it takes back, and only exact addition is order-independent. A key once present stays
-- (at 0 if need be), so a key that went to '(other)' when the object was full goes there again.
-- Once `max_keys` keys exist, a new key is folded into '(other)': the object stays bounded
-- whatever strings clients send. Readers skip counts <= 0.
CREATE FUNCTION argus_counter_merge(p_counters jsonb, p_deltas jsonb, p_max_keys int) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
  d record;
  k text;
  n int := (SELECT count(*) FROM jsonb_object_keys(p_counters));
BEGIN
  IF p_deltas IS NULL THEN
    RETURN p_counters;
  END IF;
  FOR d IN SELECT key, value::bigint AS delta FROM jsonb_each_text(p_deltas) ORDER BY key LOOP
    CONTINUE WHEN d.delta = 0;
    k := CASE WHEN p_counters ? d.key OR n < p_max_keys THEN d.key ELSE '(other)' END;
    IF NOT p_counters ? k THEN
      n := n + 1;
    END IF;
    p_counters := jsonb_set(p_counters, ARRAY[k], to_jsonb(COALESCE((p_counters ->> k)::bigint, 0) + d.delta));
  END LOOP;
  RETURN p_counters;
END $$;

-- "Which errors were captured inside this operation": the stuck-run view attaches errors to a
-- run by operation id. Partial: only occurrences inside an operation pay for it.
CREATE INDEX issue_occurrences_operation ON issue_occurrences (project_id, operation_id) WHERE operation_id IS NOT NULL;
