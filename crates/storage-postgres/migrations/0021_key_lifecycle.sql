-- API key lifecycle (G17, docs/adr/0021): an optional expiry (rotation keeps the old key valid for
-- a grace period, then it stops resolving by itself), and who revoked a key. Resolution refuses
-- expired keys; the function keeps its grants (CREATE OR REPLACE).

ALTER TABLE api_keys ADD COLUMN expires_at timestamptz, ADD COLUMN revoked_by text;

CREATE OR REPLACE FUNCTION argus_resolve_api_key(p_hash bytea)
RETURNS TABLE (key_id uuid, tenant_id uuid, project_id uuid, kind text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public AS $$
  SELECT k.id, k.tenant_id, k.project_id, k.kind
  FROM api_keys k
  WHERE k.key_hash = p_hash AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > now())
$$;
