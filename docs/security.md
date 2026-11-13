# Security and privacy guarantees

## Inventory: routes

<!-- inventory:routes -->
| Method | Path | Credential | Isolation evidence |
|---|---|---|---|
| GET | `/health` | none | liveness, no data |
| GET | `/ready` | none | schema version only; Caddy answers 404 publicly |
| GET | `/metrics` | none | process counters (project ids on drop counters); Caddy answers 404 publicly |
| POST | `/v1/events` | ingest key | the project comes from the key; probed by the pollution phase |
| OPTIONS | `/v1/events` | none | CORS preflight, no data |
| POST | `/v1/artifact-sets` | upload / admin key (project from the key) | probe matrix |
| GET | `/v1/artifact-sets/{set_id}` | upload / admin key (project from the key) | probe matrix |
| POST | `/v1/artifact-sets/{set_id}/finalize` | upload / admin key (project from the key) | probe matrix |
| PUT | `/v1/artifact-sets/{set_id}/files/{sha256}` | upload / admin key (project from the key) | probe matrix |
| GET | `/v1/releases/{release}/commits` | upload / admin key (project from the key) | probe matrix |
| POST | `/v1/releases/{release}/commits` | upload / admin key (project from the key) | probe matrix |
| POST | `/api/v1/auth/login` | dashboard session | e-mail + password; product.rs::dashboard_login_cookie_and_csrf |
| POST | `/api/v1/auth/logout` | dashboard session | ends the caller's own session only |
| GET | `/api/v1/auth/me` | dashboard session | probed: lists only the caller's projects |
| GET | `/api/v1/projects` | dashboard session | probed: lists only the caller's projects |
| GET | `/api/v1/projects/{project}/issues` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}` | read / admin / fix key, dashboard session | probe matrix |
| PATCH | `/api/v1/projects/{project}/issues/{issue}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/events` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/bundle` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/timeline` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/traces/{trace_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/operations/{operation_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/compare` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/artifact-sets/{set_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/health/sdk` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/errors` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/web-vitals` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/mobile-vitals` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/subjects/delete` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alert-rules` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/alert-rules` | admin key, dashboard writer + CSRF | probe matrix |
| PATCH | `/api/v1/projects/{project}/alert-rules/{rule_id}` | admin key, dashboard writer + CSRF | probe matrix |
| DELETE | `/api/v1/projects/{project}/alert-rules/{rule_id}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alert-rules/{rule_id}/deliveries` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/monitors` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/monitors` | admin key, dashboard writer + CSRF | probe matrix |
| DELETE | `/api/v1/projects/{project}/monitors/{slug}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/settings/ingest` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/ingest` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/stats/ingest-drops` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/settings/triage` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/triage` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/triage` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/triage` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/jobs/dead` | admin key, dashboard writer + CSRF | probe matrix |
| POST | `/api/v1/projects/{project}/jobs/{id}/rerun` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/regressions` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-verification` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/fix-verifications` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/handoff` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-attempts` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/fix-attempts` | fix / admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}` | read / admin / fix key, dashboard session | probe matrix |
| PATCH | `/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}` | fix / admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/causal-graph` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/causal-graph` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/commits` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/suspect-commits` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/repro` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/repro` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/dependencies` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/symbolication` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/symbolication` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/flags` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/flows` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/flows/{name}` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/flows/{name}/settings` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/flow-impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/flow-impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/mcp/connections` | read / admin / fix key, dashboard session | probe matrix |
| DELETE | `/api/v1/projects/{project}/mcp/connections/{id}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/.well-known/oauth-protected-resource` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| GET | `/.well-known/oauth-protected-resource/mcp` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| GET | `/.well-known/oauth-authorization-server` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| POST | `/oauth/register` | OAuth (public client + PKCE, dashboard sign-in) | anonymous client registration, no tenant data; remote_mcp.rs (anonymous floods, per-address registration, eviction) |
| GET | `/oauth/authorize` | OAuth (public client + PKCE, dashboard sign-in) | renders a sign-in step, no tenant data; remote_mcp.rs |
| GET | `/oauth/consent` | OAuth (public client + PKCE, dashboard sign-in) | lists only the signed-in user's projects; remote_mcp.rs |
| POST | `/oauth/consent` | OAuth (public client + PKCE, dashboard sign-in) | grants only a project of the user's memberships; remote_mcp.rs |
| POST | `/oauth/login` | OAuth (public client + PKCE, dashboard sign-in) | same credential check and limits as /auth/login |
| POST | `/oauth/token` | OAuth (public client + PKCE, dashboard sign-in) | PKCE + client binding; remote_mcp.rs (code replay, refresh reuse) |
| POST | `/oauth/revoke` | OAuth (public client + PKCE, dashboard sign-in) | revokes only the presenting client's token; remote_mcp.rs::cross-project revoke |
| * | `/mcp` | MCP OAuth token / project-bound read key | probed tool by tool below |
<!-- /inventory:routes -->

## Inventory: tables

<!-- inventory:tables -->
| Table | Row level security | Tenant / project columns | Verdict |
|---|---|---|---|
| `_argus_migrations` | off | — | no RLS: schema versions; the runtime role may only read it |
| `alert_deliveries` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `alert_rules` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `api_keys` | ENABLE | tenant_id, project_id | tenant policy, ENABLE (definer lookup argus_resolve_api_key) |
| `artifact_debug_ids` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `artifact_sets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `artifacts` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `audit_log` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `blobs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `causal_links` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `causal_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `deletion_requests` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_calls` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_examinations` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_rollups` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `error_event_waits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `error_events` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `event_dedup` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `events` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `fix_attempts` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flag_exposure` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_actors` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_buckets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flows` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `ingest_drops` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_fingerprints` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `jobs` | off | tenant_id, project_id | no RLS: infrastructure queue (ADR 0004): payload carries ids only; the worker re-enters the job's tenant with tenant_tx |
| `mcp_access_tokens` | ENABLE | tenant_id | tenant policy, ENABLE (definer lookup argus_resolve_mcp_access) |
| `mcp_grants` | ENABLE | tenant_id, project_id | tenant policy, ENABLE (definer lookup argus_resolve_mcp_access / argus_find_mcp_refresh) |
| `memberships` | off | tenant_id | no RLS: user ↔ tenant; read for the signed-in user only |
| `monitors` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `oauth_clients` | off | — | no RLS: anonymous OAuth registrations, before any tenant is known; hold no secret |
| `occurrence_flags` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `perf_buckets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `processing_ledger` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `projects` | ENABLE + FORCE | tenant_id | tenant policy, FORCE |
| `release_commit_sets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_commits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_owner_rules` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_scopes` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_signal_scopes` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_signals` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_traffic` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `releases` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `repo_commits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `session_flags` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `sessions` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `signal_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `subject_tombstones` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `tenants` | off | — | no RLS: the tenant list itself; read only through credential resolution and the CLI |
| `triage_budget` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `triage_reservations` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `triage_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `user_sessions` | off | — | no RLS: looked up by the hash of the session token |
| `users` | off | — | no RLS: dashboard accounts are global (one login, several memberships); reached by e-mail at sign-in |
<!-- /inventory:tables -->
