//! Tenants, projects, API keys, dashboard users and sessions.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::{Db, Result, StorageError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Ingest,
    Upload,
    Read,
    Admin,
    /// Reads like `Read` and may report fix attempts; held by a fix runner next to a coding agent.
    Fix,
}

impl KeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyKind::Ingest => "ingest",
            KeyKind::Upload => "upload",
            KeyKind::Read => "read",
            KeyKind::Admin => "admin",
            KeyKind::Fix => "fix",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "ingest" => KeyKind::Ingest,
            "upload" => KeyKind::Upload,
            "read" => KeyKind::Read,
            "admin" => KeyKind::Admin,
            "fix" => KeyKind::Fix,
            _ => return None,
        })
    }
    fn token_prefix(self) -> &'static str {
        match self {
            KeyKind::Ingest => "argus_pk_",
            KeyKind::Upload => "argus_up_",
            KeyKind::Read => "argus_rk_",
            KeyKind::Admin => "argus_ak_",
            KeyKind::Fix => "argus_fk_",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedKey {
    pub key_id: Uuid,
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: KeyKind,
}

pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// 244 bits of randomness from two v4 UUIDs; only the SHA-256 is stored.
pub fn generate_token(kind: KeyKind) -> String {
    format!("{}{}{}", kind.token_prefix(), Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub async fn resolve_key(pool: &PgPool, token: &str) -> Result<Option<ResolvedKey>> {
    let row = sqlx::query("SELECT key_id, tenant_id, project_id, kind FROM argus_resolve_api_key($1)").bind(hash_token(token)).fetch_optional(pool).await?;
    Ok(row.and_then(|r| {
        Some(ResolvedKey {
            key_id: r.get("key_id"),
            tenant_id: r.get("tenant_id"),
            project_id: r.get("project_id"),
            kind: KeyKind::parse(r.get::<String, _>("kind").as_str())?,
        })
    }))
}

#[derive(Debug, Clone)]
pub struct Project {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub slug: String,
    pub name: String,
}

impl Db {
    pub async fn create_tenant(&self, name: &str) -> Result<Uuid> {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO tenants (id, name) VALUES ($1, $2)").bind(id).bind(name).execute(self.pool()).await?;
        Ok(id)
    }

    pub async fn find_tenant_by_name(&self, name: &str) -> Result<Option<Uuid>> {
        let row = sqlx::query("SELECT id FROM tenants WHERE name = $1 ORDER BY created_at LIMIT 1").bind(name).fetch_optional(self.pool()).await?;
        Ok(row.map(|r| r.get("id")))
    }

    pub async fn list_tenant_ids(&self) -> Result<Vec<Uuid>> {
        let rows = sqlx::query("SELECT id FROM tenants ORDER BY created_at").fetch_all(self.pool()).await?;
        Ok(rows.iter().map(|r| r.get("id")).collect())
    }

    pub async fn create_project(&self, tenant_id: Uuid, slug: &str, name: &str) -> Result<Project> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO projects (id, tenant_id, slug, name) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(tenant_id)
            .bind(slug)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Project { id, tenant_id, slug: slug.into(), name: name.into() })
    }

    pub async fn list_projects(&self, tenant_id: Uuid) -> Result<Vec<Project>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let rows = sqlx::query("SELECT id, tenant_id, slug, name FROM projects ORDER BY created_at").fetch_all(&mut *tx).await?;
        Ok(rows.iter().map(|r| Project { id: r.get("id"), tenant_id: r.get("tenant_id"), slug: r.get("slug"), name: r.get("name") }).collect())
    }

    /// Resolves a project by id or slug inside the tenant. Returns `None` for other tenants'
    /// projects exactly as for non-existent ones (no existence oracle).
    pub async fn find_project(&self, tenant_id: Uuid, id_or_slug: &str) -> Result<Option<Project>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let row = match Uuid::parse_str(id_or_slug) {
            Ok(id) => sqlx::query("SELECT id, tenant_id, slug, name FROM projects WHERE id = $1").bind(id).fetch_optional(&mut *tx).await?,
            Err(_) => sqlx::query("SELECT id, tenant_id, slug, name FROM projects WHERE slug = $1").bind(id_or_slug).fetch_optional(&mut *tx).await?,
        };
        Ok(row.map(|r| Project { id: r.get("id"), tenant_id: r.get("tenant_id"), slug: r.get("slug"), name: r.get("name") }))
    }

    /// Creates an API key and returns the plaintext token (shown once).
    pub async fn create_api_key(&self, tenant_id: Uuid, project_id: Option<Uuid>, kind: KeyKind, name: &str) -> Result<String> {
        let token = generate_token(kind);
        let mut tx = self.tenant_tx(tenant_id).await?;
        sqlx::query("INSERT INTO api_keys (id, tenant_id, project_id, kind, key_hash, prefix, name) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(project_id)
            .bind(kind.as_str())
            .bind(hash_token(&token))
            .bind(&token[..17])
            .bind(name)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(token)
    }

    pub async fn revoke_api_key(&self, tenant_id: Uuid, prefix: &str) -> Result<u64> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let n = sqlx::query("UPDATE api_keys SET revoked_at = now() WHERE prefix = $1 AND revoked_at IS NULL")
            .bind(prefix)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n)
    }

    // --- key lifecycle (G17): every change writes its audit row in the same transaction -------

    /// Creates a key as `actor`, optionally expiring, and records `key.create` (prefix, kind,
    /// name, expiry; never the token). Returns the plaintext token (shown once).
    pub async fn issue_api_key(
        &self,
        tenant_id: Uuid,
        project_id: Uuid,
        kind: KeyKind,
        name: &str,
        expires_at: Option<DateTime<Utc>>,
        actor: &str,
    ) -> Result<String> {
        let token = generate_token(kind);
        let mut tx = self.tenant_tx(tenant_id).await?;
        insert_key(&mut tx, tenant_id, project_id, kind, &token, name, expires_at).await?;
        audit_in(
            &mut tx,
            tenant_id,
            Some(project_id),
            actor,
            "key.create",
            Some(&token[..17]),
            serde_json::json!({ "kind": kind.as_str(), "name": name, "expires_at": expires_at }),
        )
        .await?;
        tx.commit().await?;
        Ok(token)
    }

    /// Keys of a tenant (optionally one project), newest first. Prefixes only, never hashes.
    pub async fn list_api_keys(&self, tenant_id: Uuid, project_id: Option<Uuid>) -> Result<Vec<KeyRow>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let rows = sqlx::query(
            "SELECT id, project_id, kind, prefix, name, created_at, expires_at, revoked_at, revoked_by FROM api_keys
             WHERE $1::uuid IS NULL OR project_id = $1 ORDER BY created_at DESC",
        )
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows
            .iter()
            .map(|r| KeyRow {
                id: r.get("id"),
                project_id: r.get("project_id"),
                kind: r.get("kind"),
                prefix: r.get("prefix"),
                name: r.get("name"),
                created_at: r.get("created_at"),
                expires_at: r.get("expires_at"),
                revoked_at: r.get("revoked_at"),
                revoked_by: r.get("revoked_by"),
            })
            .collect())
    }

    /// Revokes the live key with this prefix as `actor` and records `key.revoke`. Returns how
    /// many keys were revoked (0: none live with that prefix). Refuses an ambiguous prefix.
    pub async fn revoke_api_key_as(&self, tenant_id: Uuid, prefix: &str, actor: &str) -> Result<u64> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let live = live_keys(&mut tx, prefix).await?;
        if live.len() > 1 {
            return Err(StorageError::Other(format!("{} live keys share the prefix {prefix}; revoke by a longer prefix", live.len())));
        }
        let n = sqlx::query("UPDATE api_keys SET revoked_at = now(), revoked_by = $2 WHERE prefix = $1 AND revoked_at IS NULL")
            .bind(prefix)
            .bind(actor)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if let Some((_, project_id, kind)) = live.first() {
            audit_in(&mut tx, tenant_id, *project_id, actor, "key.revoke", Some(prefix), serde_json::json!({ "kind": kind })).await?;
        }
        tx.commit().await?;
        Ok(n)
    }

    /// Replaces the live key with this prefix: a new key of the same kind, project and name, and
    /// the old one expiring after `grace` (zero: revoked now). For an ingest key embedded in
    /// shipped apps the grace is how long the old builds keep reporting. Records `key.rotate`.
    /// Returns the new plaintext token, or `None` when no live key has that prefix.
    pub async fn rotate_api_key(&self, tenant_id: Uuid, prefix: &str, grace: chrono::Duration, actor: &str) -> Result<Option<String>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let live = live_keys(&mut tx, prefix).await?;
        if live.len() > 1 {
            return Err(StorageError::Other(format!("{} live keys share the prefix {prefix}; rotate by a longer prefix", live.len())));
        }
        let Some((id, project_id, kind)) = live.into_iter().next() else { return Ok(None) };
        let (kind, project_id) = match (KeyKind::parse(&kind), project_id) {
            (Some(k), Some(p)) => (k, p),
            _ => return Err(StorageError::Other("only project keys can be rotated".into())),
        };
        let name: String = sqlx::query("SELECT name FROM api_keys WHERE id = $1").bind(id).fetch_one(&mut *tx).await?.get(0);
        if grace <= chrono::Duration::zero() {
            sqlx::query("UPDATE api_keys SET revoked_at = now(), revoked_by = $2 WHERE id = $1").bind(id).bind(actor).execute(&mut *tx).await?;
        } else {
            // Only ever shortens an expiry: rotating twice cannot extend the old key's life.
            sqlx::query("UPDATE api_keys SET expires_at = LEAST(COALESCE(expires_at, 'infinity'), now() + $2) WHERE id = $1")
                .bind(id)
                .bind(grace)
                .execute(&mut *tx)
                .await?;
        }
        let token = generate_token(kind);
        insert_key(&mut tx, tenant_id, project_id, kind, &token, &name, None).await?;
        audit_in(
            &mut tx,
            tenant_id,
            Some(project_id),
            actor,
            "key.rotate",
            Some(prefix),
            serde_json::json!({ "kind": kind.as_str(), "new_prefix": &token[..17], "grace_seconds": grace.num_seconds().max(0) }),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(token))
    }

    /// Removes a user's membership of one tenant as `actor` and records `user.remove`. From the
    /// next request on, the user's sessions no longer reach the tenant, and every MCP connection
    /// the user approved for its projects stops resolving (the resolver requires membership).
    pub async fn remove_membership(&self, tenant_id: Uuid, email: &str, actor: &str) -> Result<bool> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let n = sqlx::query("DELETE FROM memberships m USING users u WHERE m.user_id = u.id AND m.tenant_id = $1 AND lower(u.email) = lower($2)")
            .bind(tenant_id)
            .bind(email)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n > 0 {
            audit_in(&mut tx, tenant_id, None, actor, "user.remove", Some(email), serde_json::json!({})).await?;
        }
        tx.commit().await?;
        Ok(n > 0)
    }

    /// Ends every dashboard session of a user (sign out everywhere) and records
    /// `user.sessions_revoke` in each tenant the user belongs to. Returns the sessions ended.
    pub async fn revoke_user_sessions(&self, email: &str, actor: &str) -> Result<u64> {
        let mut tx = self.pool().begin().await?;
        let n = sqlx::query("DELETE FROM user_sessions s USING users u WHERE s.user_id = u.id AND lower(u.email) = lower($1)")
            .bind(email)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let tenants: Vec<Uuid> = sqlx::query("SELECT m.tenant_id FROM memberships m JOIN users u ON u.id = m.user_id WHERE lower(u.email) = lower($1)")
            .bind(email)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect();
        tx.commit().await?;
        for tenant in tenants {
            self.audit(tenant, None, actor, "user.sessions_revoke", Some(email), serde_json::json!({ "sessions": n })).await?;
        }
        Ok(n)
    }

    /// Audit rows of a tenant (optionally one project), newest first.
    pub async fn list_audit(&self, tenant_id: Uuid, project_id: Option<Uuid>, limit: i64) -> Result<Vec<serde_json::Value>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let rows = sqlx::query(
            "SELECT jsonb_build_object('at', at, 'project_id', project_id, 'actor', actor, 'action', action, 'target', target, 'detail', detail)
             FROM audit_log WHERE $1::uuid IS NULL OR project_id = $1 ORDER BY at DESC, id DESC LIMIT $2",
        )
        .bind(project_id)
        .bind(limit.clamp(1, 10_000))
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    // --- dashboard users ---------------------------------------------------------------------

    pub async fn create_user(&self, tenant_id: Uuid, email: &str, password_hash: &str, role: &str) -> Result<Uuid> {
        let mut tx = self.pool().begin().await?;
        let row = sqlx::query(
            "INSERT INTO users (id, email, password_hash) VALUES ($1, $2, $3)
             ON CONFLICT (lower(email)) DO UPDATE SET password_hash = EXCLUDED.password_hash RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(email)
        .bind(password_hash)
        .fetch_one(&mut *tx)
        .await?;
        let user_id: Uuid = row.get("id");
        sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role) VALUES ($1, $2, $3)
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET role = EXCLUDED.role",
        )
        .bind(tenant_id)
        .bind(user_id)
        .bind(role)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(user_id)
    }

    pub async fn find_user_by_email(&self, email: &str) -> Result<Option<(Uuid, String)>> {
        let row = sqlx::query("SELECT id, password_hash FROM users WHERE lower(email) = lower($1)").bind(email).fetch_optional(self.pool()).await?;
        Ok(row.map(|r| (r.get("id"), r.get("password_hash"))))
    }

    pub async fn create_user_session(&self, user_id: Uuid, token: &str, csrf: &str, expires_at: DateTime<Utc>) -> Result<()> {
        sqlx::query("INSERT INTO user_sessions (token_hash, user_id, csrf_token, expires_at) VALUES ($1, $2, $3, $4)")
            .bind(hash_token(token))
            .bind(user_id)
            .bind(csrf)
            .bind(expires_at)
            .execute(self.pool())
            .await?;
        Ok(())
    }

    /// Returns (user_id, email, csrf_token, memberships[(tenant_id, role)]).
    pub async fn resolve_user_session(&self, token: &str) -> Result<Option<UserSession>> {
        let row = sqlx::query(
            "SELECT s.user_id, s.csrf_token, u.email FROM user_sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token_hash = $1 AND s.expires_at > now()",
        )
        .bind(hash_token(token))
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else { return Ok(None) };
        let user_id: Uuid = row.get("user_id");
        let ms = sqlx::query("SELECT tenant_id, role FROM memberships WHERE user_id = $1 ORDER BY created_at").bind(user_id).fetch_all(self.pool()).await?;
        Ok(Some(UserSession {
            user_id,
            email: row.get("email"),
            csrf_token: row.get("csrf_token"),
            memberships: ms.iter().map(|r| (r.get("tenant_id"), r.get("role"))).collect(),
        }))
    }

    pub async fn delete_user_session(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM user_sessions WHERE token_hash = $1").bind(hash_token(token)).execute(self.pool()).await?;
        Ok(())
    }

    pub async fn audit(
        &self,
        tenant_id: Uuid,
        project_id: Option<Uuid>,
        actor: &str,
        action: &str,
        target: Option<&str>,
        detail: serde_json::Value,
    ) -> Result<()> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        sqlx::query("INSERT INTO audit_log (tenant_id, project_id, actor, action, target, detail) VALUES ($1, $2, $3, $4, $5, $6)")
            .bind(tenant_id)
            .bind(project_id)
            .bind(actor)
            .bind(action)
            .bind(target)
            .bind(detail)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// One API key as `argus keys list` shows it: never the token or its hash.
#[derive(Debug, Clone, serde::Serialize)]
pub struct KeyRow {
    pub id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: String,
    pub prefix: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<String>,
}

async fn insert_key(
    tx: &mut crate::Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    kind: KeyKind,
    token: &str,
    name: &str,
    expires_at: Option<DateTime<Utc>>,
) -> Result<()> {
    sqlx::query("INSERT INTO api_keys (id, tenant_id, project_id, kind, key_hash, prefix, name, expires_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)")
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(project_id)
        .bind(kind.as_str())
        .bind(hash_token(token))
        .bind(&token[..17])
        .bind(name)
        .bind(expires_at)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Live (not revoked, not expired) keys with this prefix: (id, project, kind).
async fn live_keys(tx: &mut crate::Tx, prefix: &str) -> Result<Vec<(Uuid, Option<Uuid>, String)>> {
    let rows = sqlx::query("SELECT id, project_id, kind FROM api_keys WHERE prefix = $1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now())")
        .bind(prefix)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
}

async fn audit_in(
    tx: &mut crate::Tx,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
    actor: &str,
    action: &str,
    target: Option<&str>,
    detail: serde_json::Value,
) -> Result<()> {
    sqlx::query("INSERT INTO audit_log (tenant_id, project_id, actor, action, target, detail) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(tenant_id)
        .bind(project_id)
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(detail)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct UserSession {
    pub user_id: Uuid,
    pub email: String,
    pub csrf_token: String,
    pub memberships: Vec<(Uuid, String)>,
}

impl From<&str> for StorageError {
    fn from(s: &str) -> Self {
        StorageError::Other(s.to_string())
    }
}
