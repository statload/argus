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
