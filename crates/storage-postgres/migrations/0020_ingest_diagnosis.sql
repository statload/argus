-- Integration diagnosis (docs/adr/0022, G5): what ingest turned away, per project.
--
-- Quota and sampling drops already have their rollup (`ingest_drops`, migration 0006). Everything
-- else ingest answers without storing — a revoked key or a key of the wrong kind that still
-- names this project, a batch that does not parse, an event that fails validation, a duplicate,
-- an event of a deleted subject, the rate limiter, backpressure — was only a Prometheus counter
-- without a project. This table keeps it per project / minute / class / reason, with the newest
-- example (its detail text as ingest answered it, and the event id when there was one), so
-- "why does Argus not show my error?" can be answered for one project. Written like
-- `ingest_drops`: in-memory deltas, one upsert per key per flush, never a write per event.

CREATE TABLE ingest_rejections (
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  bucket         timestamptz NOT NULL,   -- start of the minute (server clock)
  class          text NOT NULL CHECK (class IN ('auth', 'request', 'event', 'duplicate')),
  reason         text NOT NULL CHECK (reason ~ '^[a-z0-9_:.-]{1,64}$'),
  count          bigint NOT NULL CHECK (count > 0),
  last_at        timestamptz NOT NULL,
  -- What ingest answered for the newest one (bounded; never event content).
  last_detail    text CHECK (length(last_detail) <= 300),
  last_event_id  uuid,
  PRIMARY KEY (project_id, bucket, class, reason),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX ingest_rejections_tenant_bucket ON ingest_rejections (tenant_id, bucket);

ALTER TABLE ingest_rejections ENABLE ROW LEVEL SECURITY;
ALTER TABLE ingest_rejections FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON ingest_rejections USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON ingest_rejections TO argus_app;

-- A credential ingest refused still names its project when the key exists but is revoked (or is
-- of another kind): that is the one case a project can be told "your app sends a revoked key".
-- Like `argus_resolve_api_key` this runs before the tenant is known, so it is a definer
-- function; it returns nothing but ids, the kind and the revocation time.
CREATE FUNCTION argus_api_key_status(p_hash bytea)
RETURNS TABLE (tenant_id uuid, project_id uuid, kind text, revoked_at timestamptz)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public AS $$
  SELECT k.tenant_id, k.project_id, k.kind, k.revoked_at
  FROM api_keys k
  WHERE k.key_hash = p_hash
$$;
REVOKE ALL ON FUNCTION argus_api_key_status(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION argus_api_key_status(bytea) TO argus_app;
