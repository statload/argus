# ADR 0017 — Remote MCP: Streamable HTTP endpoint and an OAuth 2.1 authorization server inside Argus

Status: accepted · 2026-11-13 · Builds on ADR 0004 (tenant isolation), ADR 0008 (triage; untrusted evidence)
Code: `crates/mcp/src/lib.rs` (`Backend`, `streamable_http_service`), `crates/server/src/mcp/` (`mod.rs` endpoint,
authentication, limits, in-process backend; `oauth.rs`; `page.rs`; `connections.rs`), `crates/server/src/auth.rs`,
`crates/storage-postgres/src/mcp.rs`, migration `0018`
Setup: `docs/mcp-remote.md` · Proof: `crates/e2e/tests/remote_mcp.rs` (10 tests), unit tests in `crates/mcp` and
`crates/server/src/mcp/`

## The question

`argus mcp` speaks stdio only, so a hosted client (a claude.ai custom connector) cannot reach it, and Claude Code
needs the binary and a read key on the developer's machine. The owner wants Claude, with its own reasoning and the
user's subscription, to pull evidence from Argus over MCP directly. Paid triage (ADR 0008) stays an option; this is
the main road.

## What the clients accept (read 2026-11-13; no page shows a date)

| Fact | Source |
|---|---|
| Current MCP revision is **2026-07-28**: one endpoint, POST only, no `initialize` (`server/discover`), **no protocol sessions** (SEP-2567), GET/DELETE may answer 405; server MUST validate `Origin` (403 when invalid) | modelcontextprotocol.io/specification/versioning, `/specification/2026-07-28/basic/transports/streamable-http`, `/2026-07-28/changelog` |
| Authorization (2026-07-28): servers MUST serve RFC 9728 protected resource metadata (via `WWW-Authenticate: … resource_metadata=` on 401 or the well-known path); AS MUST serve RFC 8414 or OIDC metadata; PKCE S256; clients send RFC 8707 `resource`; servers MUST accept only tokens issued for them and MUST NOT pass tokens through; refresh tokens of public clients MUST rotate; `iss` in the authorization response SHOULD be sent; CIMD SHOULD, DCR MAY (deprecated), pre-registration SHOULD | `/specification/2026-07-28/basic/authorization` and its `authorization-server-discovery`, `client-registration`, `security-considerations` pages |
| Claude's connector client follows the 2025-03-26 / 2025-06-18 / **2025-11-25** authorization specs; one infrastructure for claude.ai, Desktop, mobile, Claude Code, Cowork | claude.com/docs/connectors/building/authentication.md |
| claude.ai custom connector auth: OAuth with **DCR** (supported by default), OAuth with **CIMD** (supported by default; chosen only if AS metadata has `client_id_metadata_document_supported: true` and `none` auth, else DCR), **your own OAuth client ID** (secret optional), **no sign-in**; **request headers** (static bearer) are **beta for a limited set of organizations**; `client_credentials` not supported | same page; claude.com/docs/connectors/custom/add-unlisted.md |
| Redirect URIs: `https://claude.ai/api/mcp/auth_callback` (hosted apps); Claude Code: loopback `http://localhost:<any port>/callback` and `http://127.0.0.1/callback`, port ignored | authentication.md |
| A 401 is required to start sign-in; only the first `authorization_servers` entry is used; PRM `resource` must equal the URL the user typed; `/token` must take form-urlencoded; refresh on 401 and ≤ 5 min before expiry; `invalid_grant` for a dead refresh token; 10 s limit on discovery / registration / token, 30 s on refresh; `offline_access` appended if the AS lists it | authentication.md |
| Traffic comes from `160.79.104.0/21`; the server and AS must be reachable from it | authentication.md; platform.claude.com/docs/en/api/ip-addresses |
| Plans: Free (one custom connector), Pro, Max, Ultra, Team, Enterprise; on Team / Enterprise an Owner adds it, members connect with their own account | add-unlisted.md |
| Transport: Streamable HTTP; legacy SSE still accepted but deprecated | claude.com/docs/connectors/building/index.md |
| Claude Code: `claude mcp add --transport http <name> <url>`, `--header "Authorization: Bearer …"`, scopes `local` / `project` / `user`, `${VAR}` expansion in `headers`; OAuth via `/mcp` or `claude mcp login <name>`; DCR and CIMD automatic; `--client-id`, `--client-secret`, `--callback-port`; 401 **or 403** marks a server as needing sign-in | code.claude.com/docs/en/mcp |

So: OAuth is the only way every claude.ai user can connect; DCR is the registration method both clients use when CIMD
is not advertised; a static bearer header works for Claude Code today and for claude.ai only in beta organizations.

## Decision

### 1. Transport: `/mcp` in the Argus server, same tools, same code

`crates/mcp` now answers each tool's GET through a `Backend`. Over stdio it is the old HTTP call with the configured
key; inside the server it is an in-process request to the same query router (`/api/v1/projects/{project}/…`),
carrying the caller's own credential. The tool definitions, their read-only annotations and the `call_tool` path are
shared, so the two transports cannot drift; the existing unit test (every tool `read_only_hint = true`, exact names)
covers both, and the e2e test asserts the same over HTTP.

rmcp 3.9.0 (`transport-streamable-http-server`) serves it **stateless** (`NeverSessionManager`,
`legacy_session_mode = false`) with JSON answers. Both lifecycles work: `initialize` (what Claude's client speaks
today) and 2026-07-28 `server/discover`; e2e drives both with rmcp's client. No session id exists, so there is no
session to fix or hijack: every request is authenticated on its own.

Off by default: `ARGUS_MCP_REMOTE=true` and `ARGUS_PUBLIC_URL` (https, or http on loopback for development).

### 2. Two credentials, each exactly one project, read-only

| Credential | For | Mapping |
|---|---|---|
| OAuth access token `argus_mt_…` | claude.ai (all plans), Claude Code `/mcp` | the grant's project; scope `argus:read`; audience `{public}/mcp` |
| `read` API key bound to a project | Claude Code `--header`, claude.ai request headers (beta orgs) | the key's project |

Refused with 403 `insufficient_scope`: admin, fix, ingest, upload keys and tenant-wide read keys. A credential in the
query string is refused (400). The access token is honoured by the query API only on the endpoint's own in-process
requests, which carry a per-process random header (`x-argus-mcp-internal`, constant-time compared): presented to
`/api/v1` directly it is 401 (RFC 8707 audience; no token passthrough). A `project` argument naming any other
project is looked up inside the credential's scope like every API request and reads as `not_found` (ADR 0004).

### 3. A minimal OAuth 2.1 authorization server

| Piece | Choice |
|---|---|
| Discovery | `/.well-known/oauth-protected-resource[/mcp]` (RFC 9728), `/.well-known/oauth-authorization-server` (RFC 8414); 401 carries `resource_metadata` and `scope` |
| Registration | `POST /oauth/register` (RFC 7591), public clients only (`token_endpoint_auth_method: none`); redirect URIs https, or http on loopback; ≤ 5; never-used clients dropped after 24 h; at most 5 000, a full table drops the oldest never-used one (a used client is never dropped); 20 registrations then one per 6 s per client address (behind Caddy the forwarded address, `ARGUS_TRUST_FORWARDED_FOR`) |
| Authorization | code + PKCE S256 only; exact redirect match except loopback port (RFC 8252 §7.3); `resource` must be `/mcp`; `iss` returned (RFC 9207); every error before consent is shown on a page, never redirected (a dynamically registered redirect URI is untrusted; RFC 9700 §4.11.2); only `access_denied` after the user decided goes back. The pending request is carried by the browser, signed (HMAC-SHA256, per-process key, 10 min), so anonymous requests store nothing |
| Consent | server-rendered, no script, all values escaped; sign-in with the dashboard e-mail + password through the dashboard's own check and limits, which opens a dashboard session; one project chosen from the user's memberships; redirect host shown, loopback called out; CSRF token of the session; a form post must carry this server's `Origin`, or `Sec-Fetch-Site: same-origin` where the browser sends `Origin: null` (pages use `Referrer-Policy: same-origin`; Caddy's `no-referrer` is only a default); approvals limited per user |
| Tokens | access 1 h; refresh 30 days from last use, rotated on every use; a replayed old refresh token revokes the grant; code 60 s, single use (a failed exchange burns it) |
| Revocation | `POST /oauth/revoke` (RFC 7009); `DELETE /api/v1/projects/{p}/mcp/connections/{id}` (admin key or dashboard writer); removing the user from the tenant ends the grant; revoking a read key as before. Effect: immediate in this process, else within the 30 s token cache |
| Storage | migration 0018: `oauth_clients`, `mcp_grants`, `mcp_access_tokens` (hashes only); ENABLE (not FORCE) RLS on grants and tokens, like `api_keys`: the runtime role is never owner, and FORCE would hide every row from the SECURITY DEFINER lookups wherever the owner is not a superuser (managed Postgres); the lookups also require membership |

The dashboard session cookie is `SameSite=Strict`, so it is not sent on the cross-site navigation from claude.ai;
`/oauth/authorize` continues with a same-site navigation (meta refresh plus a visible link) that carries it, and
signing in on the page works when it does not.

### 4. Limits, audit

- `Origin` must be the public origin (403, checked before authentication); `Host` must be the public host (rmcp).
- Body ≤ 64 KiB (413); per credential 2 req/s, burst 60 (429) and 4 in flight; 32 in flight for the endpoint (503);
  30 s per tool query, 45 s per request.
- Audit log: `mcp.connect` (user, client, redirect, grant), every `mcp.tool_call` (actor `mcp:<grant>` or
  `key:<id>`, tool, outcome), `mcp.revoke` (who, why). `GET …/mcp/connections` lists user, client, created, last used.
- Metrics: `argus_mcp_tool_calls_total{transport="http",result}`.

## Alternatives

- **Static bearer only.** Works for Claude Code; claude.ai only in beta organizations, and the key is one shared,
  long-lived organization credential. Kept as the second path, not the only one.
- **CIMD.** Preferred by the 2026-07-28 spec and Claude. It needs Argus to fetch a client's metadata URL (an
  outbound request chosen by the client: SSRF surface, caching, an allow-list). Not built yet; DCR is what both Claude
  clients fall back to when it is not advertised, and the metadata does not advertise it.
- **External IdP (Auth0, Keycloak…).** Another service to run for a single-host self-hosted product, and the grant
  would still have to map to one Argus project.
- **Sessions (stateful transport).** Needs binding the session to the credential, an in-memory store and GET
  streams nobody uses here (every tool is request/response). Stateless removes the fixation class.
- **Token in the URL** (`/mcp?key=…`). Ends up in access logs, proxies and history; refused outright.

## Deploy

Env: `ARGUS_MCP_REMOTE=true` on the server (compose passes `${ARGUS_MCP_REMOTE:-false}`); `ARGUS_PUBLIC_URL` is
already `https://${ARGUS_DOMAIN}` in compose. Migration `0018` (run by the `migrate` service). Caddy: its `Referrer-Policy` and CSP became defaults (`?`) so the OAuth pages keep their own (it
proxies every path, preserves `Host`, terminates TLS; `/mcp`, `/oauth/*`, `/.well-known/oauth-*` reach the server).
The host must be reachable from `160.79.104.0/21` for claude.ai. A dashboard user (bootstrap `--admin-email`) is
needed to approve connections.

## Not done

- CIMD (`client_id_metadata_document_supported`): fetcher with https-only, public-address-only, size and time limits,
  cache, plus tests — about one day.
- Dashboard page for connections (list / revoke exists as API): about half a day.
- Audit log has no read API or page yet; rows are queryable in Postgres.
- Rate limits are per process (single-server deployment, ADR 0001). Token / revocation requests are limited per
  client id; registration and sign-in per client address, which behind a proxy needs `ARGUS_TRUST_FORWARDED_FOR`
  (compose sets it). `/mcp` allows 32 requests in flight in total, 4 per credential: a few tenants together can fill it.
- Not yet tried against the real claude.ai and Claude Code clients (no deployment from this branch).
