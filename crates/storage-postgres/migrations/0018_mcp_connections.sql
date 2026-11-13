-- Remote MCP connections (docs/adr/0017).
--
-- Argus is its own OAuth 2.1 authorization server for the `/mcp` endpoint: a client such as
-- claude.ai or Claude Code registers itself (RFC 7591), a dashboard user signs in on Argus's
-- consent page and picks ONE project, and the client gets a short-lived access token and a
-- rotating refresh token for that project, read-only.
--
--   oauth_clients     : registered clients. Global (registration happens before anybody signs in);
--                       holds no secret: every client is public and proves itself with PKCE.
--   mcp_grants        : one row per approved connection = one user, one client, one project.
--                       Revoking the row ends every token issued under it. The current refresh
--                       token and the one it replaced are kept as hashes: presenting the replaced
--                       one again means it was copied, and revokes the grant (OAuth 2.1 §4.3.1).
--   mcp_access_tokens : short-lived bearer tokens (hash only), each tied to a grant.
--
-- Tokens are looked up by hash before the tenant is known, so lookups go through SECURITY DEFINER
-- functions, as API keys do. For the same reason the two tenant tables are ENABLE (not FORCE) row
-- level security, like api_keys: FORCE would bind the owner too, so the definer functions would
-- see no rows wherever the migration role is not a superuser (managed Postgres such as RDS). The
-- runtime role argus_app is never owner, so every query it makes is bound by the policies.

CREATE TABLE oauth_clients (
  client_id      text PRIMARY KEY,
  client_name    text NOT NULL,
  redirect_uris  text[] NOT NULL CHECK (cardinality(redirect_uris) BETWEEN 1 AND 5),
  created_at     timestamptz NOT NULL DEFAULT now(),
  last_used_at   timestamptz
);
CREATE INDEX oauth_clients_unused ON oauth_clients (created_at) WHERE last_used_at IS NULL;

CREATE TABLE mcp_grants (
  id                     uuid PRIMARY KEY,
  tenant_id              uuid NOT NULL,
  project_id             uuid NOT NULL,
  user_id                uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  client_id              text NOT NULL,
  -- Supplied by the client at registration: shown, never trusted.
  client_name            text NOT NULL,
  redirect_uri           text NOT NULL,
  scope                  text NOT NULL,
  -- The protected resource (RFC 8707) the tokens are for: this server's `/mcp` URL.
  resource               text NOT NULL,
  refresh_hash           bytea NOT NULL UNIQUE,
  previous_refresh_hash  bytea UNIQUE,
  refresh_expires_at     timestamptz NOT NULL,
  created_at             timestamptz NOT NULL DEFAULT now(),
  last_used_at           timestamptz,
  revoked_at             timestamptz,
  revoked_by             text,
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX mcp_grants_project ON mcp_grants (project_id, created_at DESC);

CREATE TABLE mcp_access_tokens (
  token_hash  bytea PRIMARY KEY,
  grant_id    uuid NOT NULL REFERENCES mcp_grants(id) ON DELETE CASCADE,
  tenant_id   uuid NOT NULL,
  expires_at  timestamptz NOT NULL
);
CREATE INDEX mcp_access_tokens_grant ON mcp_access_tokens (grant_id);
CREATE INDEX mcp_access_tokens_expiry ON mcp_access_tokens (expires_at);

ALTER TABLE mcp_grants ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON mcp_grants USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
ALTER TABLE mcp_access_tokens ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON mcp_access_tokens USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));

GRANT SELECT, INSERT, UPDATE, DELETE ON oauth_clients, mcp_grants, mcp_access_tokens TO argus_app;

-- A live access token: not expired, its grant not revoked, and its user still a member of the
-- grant's tenant (removing somebody from the tenant ends their connections too).
CREATE FUNCTION argus_resolve_mcp_access(p_hash bytea)
RETURNS TABLE (grant_id uuid, tenant_id uuid, project_id uuid, user_id uuid, scope text, resource text)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public AS $$
  SELECT g.id, g.tenant_id, g.project_id, g.user_id, g.scope, g.resource
  FROM mcp_access_tokens t
  JOIN mcp_grants g ON g.id = t.grant_id
  JOIN memberships m ON m.tenant_id = g.tenant_id AND m.user_id = g.user_id
  WHERE t.token_hash = p_hash AND t.expires_at > now() AND g.revoked_at IS NULL
$$;

-- The grant a refresh token belongs to, current or replaced (`is_current`), revoked or not:
-- the caller decides, so that reuse of a replaced token can revoke the grant.
CREATE FUNCTION argus_find_mcp_refresh(p_hash bytea)
RETURNS TABLE (grant_id uuid, tenant_id uuid, is_current boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public AS $$
  SELECT g.id, g.tenant_id, g.refresh_hash = p_hash
  FROM mcp_grants g
  WHERE g.refresh_hash = p_hash OR g.previous_refresh_hash = p_hash
$$;

REVOKE ALL ON FUNCTION argus_resolve_mcp_access(bytea) FROM PUBLIC;
REVOKE ALL ON FUNCTION argus_find_mcp_refresh(bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION argus_resolve_mcp_access(bytea) TO argus_app;
GRANT EXECUTE ON FUNCTION argus_find_mcp_refresh(bytea) TO argus_app;
