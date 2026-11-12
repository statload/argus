-- Argus initial schema.
-- Run by the migration role (table owner). The runtime role `argus_app` is created NOLOGIN here;
-- deployments give it a password (`argus migrate --set-app-password`). It is never owner,
-- superuser or BYPASSRLS, so FORCE ROW LEVEL SECURITY binds every tenant-scoped query it makes.

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'argus_app') THEN
    CREATE ROLE argus_app NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS;
  END IF;
END $$;

-- Tenant bound for the current transaction; set with set_config('app.tenant_id', $1, true).
CREATE FUNCTION argus_tenant() RETURNS uuid
LANGUAGE sql STABLE AS $$
  SELECT NULLIF(current_setting('app.tenant_id', true), '')::uuid
$$;

-- ---------------------------------------------------------------------------------------------
-- Control plane
-- ---------------------------------------------------------------------------------------------

CREATE TABLE tenants (
  id          uuid PRIMARY KEY,
  name        text NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE projects (
  id             uuid PRIMARY KEY,
  tenant_id      uuid NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  slug           text NOT NULL CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
  name           text NOT NULL,
  issue_counter  bigint NOT NULL DEFAULT 0,
  settings       jsonb NOT NULL DEFAULT '{}',
  created_at     timestamptz NOT NULL DEFAULT now(),
  UNIQUE (tenant_id, slug),
  UNIQUE (tenant_id, id)
);

CREATE TABLE users (
  id             uuid PRIMARY KEY,
  email          text NOT NULL,
  password_hash  text NOT NULL,
  created_at     timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX users_email_lower ON users (lower(email));

CREATE TABLE memberships (
  tenant_id   uuid NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  user_id     uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  role        text NOT NULL CHECK (role IN ('owner', 'member', 'viewer')),
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, user_id)
);
CREATE INDEX memberships_user ON memberships (user_id);

CREATE TABLE user_sessions (
  token_hash  bytea PRIMARY KEY,
  user_id     uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  csrf_token  text NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  expires_at  timestamptz NOT NULL
);

-- kind: ingest = public DSN key (project selection + quota only)
--       upload = artifact upload
--       read   = query API / MCP (read only)
--       admin  = read + issue state changes + key management
CREATE TABLE api_keys (
  id            uuid PRIMARY KEY,
  tenant_id     uuid NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
  project_id    uuid,
  kind          text NOT NULL CHECK (kind IN ('ingest', 'upload', 'read', 'admin')),
  key_hash      bytea NOT NULL UNIQUE,
  prefix        text NOT NULL,
  name          text NOT NULL DEFAULT '',
  created_at    timestamptz NOT NULL DEFAULT now(),
  revoked_at    timestamptz,
  last_used_at  timestamptz,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  CHECK (kind NOT IN ('ingest', 'upload') OR project_id IS NOT NULL)
);

-- Credential resolution happens before the tenant is known, so it goes through a definer
-- function instead of a policy hole. api_keys is ENABLE (not FORCE) RLS for that reason.
CREATE FUNCTION argus_resolve_api_key(p_hash bytea)
RETURNS TABLE (key_id uuid, tenant_id uuid, project_id uuid, kind text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public AS $$
  SELECT k.id, k.tenant_id, k.project_id, k.kind
  FROM api_keys k
  WHERE k.key_hash = p_hash AND k.revoked_at IS NULL
$$;

-- ---------------------------------------------------------------------------------------------
-- Artifacts
-- ---------------------------------------------------------------------------------------------

CREATE TABLE artifact_sets (
  id                      uuid PRIMARY KEY,
  tenant_id               uuid NOT NULL,
  project_id              uuid NOT NULL,
  artifact_set_id         text NOT NULL,
  platform                text NOT NULL,
  release                 text,
  dist                    text,
  native_release          text,
  native_build            text,
  runtime_version         text,
  update_id               text,
  is_embedded             boolean,
  git_sha                 text,
  parent_artifact_set_id  text,
  manifest_sha256         text NOT NULL,
  status                  text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ready', 'invalid')),
  created_at              timestamptz NOT NULL DEFAULT now(),
  ready_at                timestamptz,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  UNIQUE (project_id, artifact_set_id)
);

CREATE TABLE artifacts (
  id           uuid PRIMARY KEY,
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  set_id       uuid NOT NULL REFERENCES artifact_sets(id) ON DELETE CASCADE,
  kind         text NOT NULL CHECK (kind IN ('sourcemap', 'hermes_sourcemap', 'js_bundle', 'dsym', 'proguard', 'elf')),
  name         text NOT NULL,
  bundle_name  text,
  sha256       text NOT NULL,
  size         bigint NOT NULL,
  debug_id     text,
  state        text NOT NULL DEFAULT 'missing' CHECK (state IN ('missing', 'uploaded', 'invalid')),
  detail       text,
  meta         jsonb NOT NULL DEFAULT '{}',
  uploaded_at  timestamptz,
  UNIQUE (set_id, name)
);
CREATE INDEX artifacts_set_bundle ON artifacts (set_id, bundle_name) WHERE bundle_name IS NOT NULL;
CREATE INDEX artifacts_project_debug ON artifacts (project_id, debug_id) WHERE debug_id IS NOT NULL;
CREATE INDEX artifacts_project_sha ON artifacts (project_id, sha256);

-- Native debug identifiers found inside an uploaded object (verified by the server, not just declared).
CREATE TABLE artifact_debug_ids (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  artifact_id  uuid NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
  debug_id     text NOT NULL,
  arch         text,
  PRIMARY KEY (artifact_id, debug_id)
);
CREATE INDEX artifact_debug_ids_lookup ON artifact_debug_ids (project_id, debug_id);

CREATE TABLE blobs (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  sha256      text NOT NULL,
  size        bigint NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, sha256)
);

-- ---------------------------------------------------------------------------------------------
-- Events
-- ---------------------------------------------------------------------------------------------

-- Global dedup lives outside the partitioned table: a partitioned unique key must contain the
-- partition key, so `events` alone cannot guarantee one row per (project, event_id).
CREATE TABLE event_dedup (
  tenant_id          uuid NOT NULL,
  project_id         uuid NOT NULL,
  event_id           uuid NOT NULL,
  first_received_at  timestamptz NOT NULL,
  expires_at         timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, project_id, event_id)
);
CREATE INDEX event_dedup_expiry ON event_dedup (expires_at);

CREATE TABLE events (
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  event_id         uuid NOT NULL,
  received_at      timestamptz NOT NULL,
  occurred_at      timestamptz NOT NULL,
  kind             text NOT NULL,
  name             text,
  level            text,
  session_id       uuid,
  runtime_id       uuid,
  sequence         bigint,
  process_run_id   uuid,
  operation_id     uuid,
  subject_id       text,
  trace_id         text,
  span_id          text,
  parent_span_id   text,
  request_id       text,
  release          text,
  environment      text,
  platform         text,
  artifact_set_id  text,
  duration_ms      double precision,
  outcome          text,
  error_code       text,
  payload          jsonb NOT NULL,
  PRIMARY KEY (received_at, tenant_id, project_id, event_id)
) PARTITION BY RANGE (received_at);

CREATE TABLE events_default PARTITION OF events DEFAULT;

CREATE INDEX events_timeline ON events (tenant_id, project_id, session_id, occurred_at, event_id);
CREATE INDEX events_trace ON events (tenant_id, project_id, trace_id, occurred_at) WHERE trace_id IS NOT NULL;
CREATE INDEX events_operation ON events (tenant_id, project_id, operation_id, occurred_at) WHERE operation_id IS NOT NULL;
CREATE INDEX events_subject ON events (tenant_id, project_id, subject_id, occurred_at) WHERE subject_id IS NOT NULL;
CREATE INDEX events_request ON events (tenant_id, project_id, request_id) WHERE request_id IS NOT NULL;

-- Weekly partitions, created ahead of time. Partitions are owned by the migration role and get
-- no direct grants: the runtime role only reaches them through the RLS-protected parent.
CREATE FUNCTION argus_ensure_event_partitions(p_weeks_ahead int DEFAULT 4) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public AS $$
DECLARE
  week_start date := date_trunc('week', now() AT TIME ZONE 'UTC')::date;
  i int;
  d date;
  part text;
  created int := 0;
BEGIN
  FOR i IN 0..p_weeks_ahead LOOP
    d := week_start + (i * 7);
    part := format('events_p%s', to_char(d, 'YYYYMMDD'));
    IF to_regclass(part) IS NULL THEN
      EXECUTE format(
        'CREATE TABLE %I PARTITION OF events FOR VALUES FROM (%L) TO (%L)',
        part, d::timestamp AT TIME ZONE 'UTC', (d + 7)::timestamp AT TIME ZONE 'UTC');
      created := created + 1;
    END IF;
  END LOOP;
  RETURN created;
END $$;

-- Drops whole partitions that ended before the cutoff. Returns the dropped partition names.
CREATE FUNCTION argus_drop_event_partitions(p_cutoff timestamptz) RETURNS text[]
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public AS $$
DECLARE
  r record;
  dropped text[] := '{}';
  upper_bound timestamptz;
BEGIN
  FOR r IN
    SELECT c.relname
    FROM pg_inherits i
    JOIN pg_class c ON c.oid = i.inhrelid
    JOIN pg_class p ON p.oid = i.inhparent
    WHERE p.relname = 'events' AND c.relname ~ '^events_p[0-9]{8}$'
  LOOP
    upper_bound := (to_date(substring(r.relname from 9), 'YYYYMMDD') + 7)::timestamp AT TIME ZONE 'UTC';
    IF upper_bound <= p_cutoff THEN
      EXECUTE format('DROP TABLE %I', r.relname);
      dropped := dropped || r.relname;
    END IF;
  END LOOP;
  RETURN dropped;
END $$;

SELECT argus_ensure_event_partitions(4);

-- Error/crash projection with its own (longer) retention: raw payload copy + derived frames.
-- Normal timeline events live 14 days in `events`; errors live 30 days here.
CREATE TABLE error_events (
  tenant_id             uuid NOT NULL,
  project_id            uuid NOT NULL,
  event_id              uuid NOT NULL,
  received_at           timestamptz NOT NULL,
  occurred_at           timestamptz NOT NULL,
  kind                  text NOT NULL,
  session_id            uuid,
  subject_id            text,
  trace_id              text,
  release               text,
  environment           text,
  platform              text,
  artifact_set_id       text,
  payload               jsonb NOT NULL,
  derived               jsonb,
  derived_version       int NOT NULL DEFAULT 0,
  symbolication_status  text NOT NULL DEFAULT 'pending',
  issue_id              uuid,
  fingerprint           text,
  provisional           boolean NOT NULL DEFAULT false,
  processed_at          timestamptz,
  PRIMARY KEY (project_id, event_id)
);
CREATE INDEX error_events_received ON error_events (received_at);
CREATE INDEX error_events_issue ON error_events (tenant_id, project_id, issue_id, occurred_at DESC);
CREATE INDEX error_events_session ON error_events (tenant_id, project_id, session_id) WHERE session_id IS NOT NULL;

-- Which artifact an unresolved event is waiting for: `set:<artifact_set_id>` or `debug:<debug_id>`.
CREATE TABLE error_event_waits (
  tenant_id   uuid NOT NULL,
  project_id  uuid NOT NULL,
  event_id    uuid NOT NULL,
  wait_key    text NOT NULL,
  PRIMARY KEY (project_id, wait_key, event_id),
  FOREIGN KEY (project_id, event_id) REFERENCES error_events (project_id, event_id) ON DELETE CASCADE
);
CREATE INDEX error_event_waits_event ON error_event_waits (project_id, event_id);

-- ---------------------------------------------------------------------------------------------
-- Issues
-- ---------------------------------------------------------------------------------------------

CREATE TABLE releases (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  release        text NOT NULL,
  first_seen_at  timestamptz NOT NULL,
  last_seen_at   timestamptz NOT NULL,
  PRIMARY KEY (project_id, release)
);

CREATE TABLE issues (
  id                    uuid PRIMARY KEY,
  tenant_id             uuid NOT NULL,
  project_id            uuid NOT NULL,
  short_id              bigint NOT NULL,
  title                 text NOT NULL,
  culprit               text,
  error_type            text,
  level                 text NOT NULL DEFAULT 'error',
  platform              text,
  state                 text NOT NULL DEFAULT 'new' CHECK (state IN ('new', 'acknowledged', 'resolved', 'regressed')),
  provisional           boolean NOT NULL DEFAULT false,
  grouping_version      int NOT NULL,
  occurrence_count      bigint NOT NULL DEFAULT 0,
  first_seen_at         timestamptz NOT NULL,   -- server received time
  last_seen_at          timestamptz NOT NULL,
  first_occurred_at     timestamptz NOT NULL,   -- client clock
  last_occurred_at      timestamptz NOT NULL,
  first_release         text,
  last_release          text,
  resolved_at           timestamptz,
  resolved_in_release   text,
  merged_into           uuid REFERENCES issues(id),
  created_at            timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
  UNIQUE (project_id, short_id)
);
CREATE INDEX issues_list ON issues (tenant_id, project_id, state, last_seen_at DESC, id);
CREATE INDEX issues_last_seen ON issues (tenant_id, project_id, last_seen_at DESC, id);

CREATE TABLE issue_fingerprints (
  tenant_id         uuid NOT NULL,
  project_id        uuid NOT NULL,
  fingerprint       text NOT NULL,
  grouping_version  int NOT NULL,
  issue_id          uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  provisional       boolean NOT NULL DEFAULT false,
  components        jsonb NOT NULL DEFAULT '[]',
  created_at        timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, fingerprint)
);
CREATE INDEX issue_fingerprints_issue ON issue_fingerprints (issue_id);

-- Idempotent occurrence ledger: one row per event, whatever number of times it is reprocessed.
CREATE TABLE issue_occurrences (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  event_id     uuid NOT NULL,
  issue_id     uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  occurred_at  timestamptz NOT NULL,
  received_at  timestamptz NOT NULL,
  release      text,
  environment  text,
  session_id   uuid,
  subject_id   text,
  PRIMARY KEY (project_id, event_id)
);
CREATE INDEX issue_occurrences_issue ON issue_occurrences (tenant_id, project_id, issue_id, occurred_at DESC);
CREATE INDEX issue_occurrences_release ON issue_occurrences (tenant_id, project_id, release, issue_id);

CREATE TABLE sessions (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  session_id     uuid NOT NULL,
  started_at     timestamptz NOT NULL,
  last_seen_at   timestamptz NOT NULL,
  platform       text,
  release        text,
  environment    text,
  subject_id     text,
  event_count    bigint NOT NULL DEFAULT 0,
  error_count    bigint NOT NULL DEFAULT 0,
  crashed        boolean NOT NULL DEFAULT false,
  sdk_dropped    bigint NOT NULL DEFAULT 0,
  max_sequence   bigint,
  PRIMARY KEY (project_id, session_id)
);
CREATE INDEX sessions_recent ON sessions (tenant_id, project_id, last_seen_at DESC);

-- ---------------------------------------------------------------------------------------------
-- Jobs (Postgres lease queue) and processing ledger
-- ---------------------------------------------------------------------------------------------

CREATE TABLE jobs (
  id                bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  tenant_id         uuid NOT NULL,
  project_id        uuid,
  kind              text NOT NULL,
  payload           jsonb NOT NULL DEFAULT '{}',
  state             text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'dead')),
  run_at            timestamptz NOT NULL DEFAULT now(),
  attempts          int NOT NULL DEFAULT 0,
  max_attempts      int NOT NULL DEFAULT 8,
  lease_owner       text,
  lease_expires_at  timestamptz,
  lease_version     bigint NOT NULL DEFAULT 0,
  last_error        text,
  created_at        timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX jobs_claim ON jobs (run_at, id) WHERE state = 'queued';
CREATE INDEX jobs_leases ON jobs (lease_expires_at) WHERE state = 'running';
CREATE INDEX jobs_dead ON jobs (created_at) WHERE state = 'dead';

CREATE TABLE processing_ledger (
  tenant_id          uuid NOT NULL,
  project_id         uuid NOT NULL,
  event_id           uuid NOT NULL,
  processor          text NOT NULL,
  processor_version  int NOT NULL,
  completed_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, event_id, processor, processor_version)
);
CREATE INDEX processing_ledger_completed ON processing_ledger (completed_at);

-- ---------------------------------------------------------------------------------------------
-- Deletion, audit
-- ---------------------------------------------------------------------------------------------

CREATE TABLE subject_tombstones (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL,
  subject_id   text NOT NULL,
  created_at   timestamptz NOT NULL DEFAULT now(),
  expires_at   timestamptz NOT NULL,
  PRIMARY KEY (project_id, subject_id)
);

CREATE TABLE deletion_requests (
  id            uuid PRIMARY KEY,
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  subject_id    text NOT NULL,
  state         text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'completed', 'failed')),
  requested_by  text,
  requested_at  timestamptz NOT NULL DEFAULT now(),
  completed_at  timestamptz,
  detail        jsonb NOT NULL DEFAULT '{}'
);

CREATE TABLE audit_log (
  id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  tenant_id   uuid NOT NULL,
  project_id  uuid,
  actor       text NOT NULL,
  action      text NOT NULL,
  target      text,
  detail      jsonb NOT NULL DEFAULT '{}',
  at          timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX audit_log_tenant ON audit_log (tenant_id, at DESC);

-- ---------------------------------------------------------------------------------------------
-- Row level security
-- ---------------------------------------------------------------------------------------------

DO $$
DECLARE
  t text;
BEGIN
  FOREACH t IN ARRAY ARRAY[
    'projects', 'artifact_sets', 'artifacts', 'artifact_debug_ids', 'blobs',
    'event_dedup', 'events', 'error_events', 'error_event_waits',
    'releases', 'issues', 'issue_fingerprints', 'issue_occurrences', 'sessions',
    'processing_ledger', 'subject_tombstones', 'deletion_requests', 'audit_log'
  ] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format(
      'CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;

ALTER TABLE api_keys ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON api_keys
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));

-- ---------------------------------------------------------------------------------------------
-- Grants for the runtime role
-- ---------------------------------------------------------------------------------------------

GRANT USAGE ON SCHEMA public TO argus_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON
  tenants, projects, users, memberships, user_sessions, api_keys,
  artifact_sets, artifacts, artifact_debug_ids, blobs,
  event_dedup, events, error_events, error_event_waits,
  releases, issues, issue_fingerprints, issue_occurrences, sessions,
  jobs, processing_ledger, subject_tombstones, deletion_requests, audit_log
TO argus_app;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO argus_app;
REVOKE ALL ON FUNCTION argus_resolve_api_key(bytea) FROM PUBLIC;
REVOKE ALL ON FUNCTION argus_ensure_event_partitions(int) FROM PUBLIC;
REVOKE ALL ON FUNCTION argus_drop_event_partitions(timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION argus_resolve_api_key(bytea) TO argus_app;
GRANT EXECUTE ON FUNCTION argus_ensure_event_partitions(int) TO argus_app;
GRANT EXECUTE ON FUNCTION argus_drop_event_partitions(timestamptz) TO argus_app;
GRANT EXECUTE ON FUNCTION argus_tenant() TO argus_app;
