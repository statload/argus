# ADR 0021 — Credential lifecycle: expiry, rotation, immediate revocation, audited operator actions

Status: accepted · 2026-11-14 · Scope: G17 (`docs/scope/p4-saglamlastirma-kapsam.md`) · Migration 0021 ·
Evidence: `crates/e2e/tests/security_keys.rs`, `security_isolation.rs`; guarantees listed in `docs/security.md`

## Context

Before G17 an API key could be created (`argus key`, `bootstrap`) and revoked only by SQL
(`Db::revoke_api_key` had no caller outside tests). Keys never expired. The server cached every resolved key, and the
remote MCP endpoint every access token, for 30 s, so a key revoked by another process (the CLI) kept working for up
to 30 s in a running server; the same held for an MCP connection whose user was removed from the tenant. No key or
user change was written to `audit_log`, nor were artifact set registrations or commit uploads, which decide what
every later event resolves to and which commits are named as suspects.

## Decision

1. **Expiry.** `api_keys.expires_at` (nullable) and `revoked_by`; `argus_resolve_api_key` refuses an expired key
   exactly like a revoked one. `argus key --expires-days N` creates an expiring key.
2. **Rotation with grace.** `argus keys rotate <prefix> --grace-hours H` issues a key of the same kind, project and
   name and sets the old key's expiry to now + H (0: revoked now). Rotation only ever shortens an expiry. The grace is
   for ingest keys embedded in shipped builds: old builds keep reporting until the window ends.
3. **Revocation is immediate for every secret key kind.** The key cache answers only ingest keys and unknown tokens;
   read, admin, fix and upload keys are resolved from the database on every request (they are not on a hot path).
   An ingest key is public by design; its revocation or expiry takes effect within the 30 s cache TTL. MCP access
   tokens are resolved on every request (only unknown tokens are cached), so revoking a connection, or removing its
   user from the tenant (the resolver requires membership), ends access on the next request in every process.
4. **Operator actions are audited in the same transaction.** `key.create`, `key.revoke`, `key.rotate`, `user.add`
   (bootstrap), `user.remove`, `user.sessions_revoke` (actor `operator:cli` / `operator:bootstrap`), and from the
   server `artifact_set.create`, `artifact_set.finalize`, `release_commits.upload` (actor `key:<id>`). Rows hold
   key prefixes (17 characters, shown by `argus keys list`), never a token, hash or secret. `argus audit` reads them.
5. **Users.** `argus users remove <email>` deletes one membership; `argus users revoke-sessions <email>` ends every
   dashboard session. Sessions re-read memberships on every request, so both take effect at once.

## Consequences

* Two extra indexed lookups per authenticated API / MCP request; ingest is unchanged.
* Prefixes are 8 hex characters after the kind prefix: revoke / rotate refuse a prefix shared by several live keys.
* Not done: per-key `last_used_at` (it would be a write per ingest request), a dashboard UI for keys and users,
  audit of `argus jobs rerun` (CLI, no tenant context) and of sign-in attempts (counted in metrics only).
