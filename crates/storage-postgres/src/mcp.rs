//! Remote MCP connections: OAuth clients, grants and their tokens (docs/adr/0018).
//!
//! Only SHA-256 hashes of tokens are stored. A grant is one user's approval of one client for
//! one project; its tokens are read-only by construction (the server resolves them to a `read`
//! principal bound to that project).

use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

use crate::auth::hash_token;
use crate::{Db, Result};

#[derive(Debug, Clone)]
pub struct OAuthClient {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
}

/// A live access token.
#[derive(Debug, Clone)]
pub struct McpAccess {
    pub grant_id: Uuid,
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    pub scope: String,
    pub resource: String,
}

/// What the server hands out for a grant: plaintext tokens (returned once) and their expiry.
pub struct IssuedTokens<'a> {
    pub access_token: &'a str,
    pub access_expires_at: DateTime<Utc>,
    pub refresh_token: &'a str,
    pub refresh_expires_at: DateTime<Utc>,
}

pub struct NewGrant<'a> {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    pub client_id: &'a str,
    pub client_name: &'a str,
    pub redirect_uri: &'a str,
    pub scope: &'a str,
    pub resource: &'a str,
}

pub enum Refreshed {
    Rotated {
        grant_id: Uuid,
        tenant_id: Uuid,
        project_id: Uuid,
        scope: String,
    },
    /// A replaced refresh token came back: the grant is revoked now.
    Reused {
        grant_id: Uuid,
        tenant_id: Uuid,
        project_id: Uuid,
    },
    Invalid,
}

#[derive(Debug, Clone)]
pub struct GrantRow {
    pub id: Uuid,
    pub user_email: String,
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub scope: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<String>,
}

/// Registered clients that were never used are dropped after this long.
const UNUSED_CLIENT_HOURS: i64 = 24;

impl Db {
    /// Registers a client. When `max_clients` are registered, the oldest never-used one makes
    /// room (registration is anonymous: a flood of registrations must not lock real clients
    /// out, and a client that completed a sign-in is never dropped for it). Returns false only
    /// when every registered client has been used.
    pub async fn register_oauth_client(&self, client_id: &str, client_name: &str, redirect_uris: &[String], max_clients: i64) -> Result<bool> {
        let mut tx = self.pool().begin().await?;
        // Concurrent registrations count and evict one at a time.
        sqlx::query("LOCK TABLE oauth_clients IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM oauth_clients WHERE last_used_at IS NULL AND created_at < now() - make_interval(hours => $1::int)")
            .bind(UNUSED_CLIENT_HOURS as i32)
            .execute(&mut *tx)
            .await?;
        let count: i64 = sqlx::query("SELECT count(*) AS n FROM oauth_clients").fetch_one(&mut *tx).await?.get("n");
        if count >= max_clients {
            let evicted = sqlx::query(
                "DELETE FROM oauth_clients WHERE client_id IN
                   (SELECT client_id FROM oauth_clients WHERE last_used_at IS NULL ORDER BY created_at LIMIT $1)",
            )
            .bind(count - max_clients + 1)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if (evicted as i64) < count - max_clients + 1 {
                return Ok(false);
            }
        }
        sqlx::query("INSERT INTO oauth_clients (client_id, client_name, redirect_uris) VALUES ($1, $2, $3)")
            .bind(client_id)
            .bind(client_name)
            .bind(redirect_uris)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn find_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClient>> {
        let row = sqlx::query("SELECT client_id, client_name, redirect_uris FROM oauth_clients WHERE client_id = $1")
            .bind(client_id)
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(|r| OAuthClient { client_id: r.get("client_id"), client_name: r.get("client_name"), redirect_uris: r.get("redirect_uris") }))
    }

    /// Creates the grant an approved authorization code turns into, with its first tokens.
    pub async fn create_mcp_grant(&self, g: &NewGrant<'_>, tokens: &IssuedTokens<'_>) -> Result<Uuid> {
        let id = Uuid::now_v7();
        let mut tx = self.tenant_tx(g.tenant_id).await?;
        sqlx::query(
            "INSERT INTO mcp_grants (id, tenant_id, project_id, user_id, client_id, client_name, redirect_uri, scope, resource, refresh_hash, refresh_expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(id)
        .bind(g.tenant_id)
        .bind(g.project_id)
        .bind(g.user_id)
        .bind(g.client_id)
        .bind(g.client_name)
        .bind(g.redirect_uri)
        .bind(g.scope)
        .bind(g.resource)
        .bind(hash_token(tokens.refresh_token))
        .bind(tokens.refresh_expires_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO mcp_access_tokens (token_hash, grant_id, tenant_id, expires_at) VALUES ($1, $2, $3, $4)")
            .bind(hash_token(tokens.access_token))
            .bind(id)
            .bind(g.tenant_id)
            .bind(tokens.access_expires_at)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE oauth_clients SET last_used_at = now() WHERE client_id = $1").bind(g.client_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn resolve_mcp_access(&self, token: &str) -> Result<Option<McpAccess>> {
        let row = sqlx::query("SELECT grant_id, tenant_id, project_id, user_id, scope, resource FROM argus_resolve_mcp_access($1)")
            .bind(hash_token(token))
            .fetch_optional(self.pool())
            .await?;
        Ok(row.map(|r| McpAccess {
            grant_id: r.get("grant_id"),
            tenant_id: r.get("tenant_id"),
            project_id: r.get("project_id"),
            user_id: r.get("user_id"),
            scope: r.get("scope"),
            resource: r.get("resource"),
        }))
    }

    /// Exchanges a refresh token for new tokens (rotation). The presented token must be the
    /// grant's current one, unexpired, for the same client, with the user still a member.
    /// A replaced token presented again revokes the grant.
    pub async fn refresh_mcp_grant(&self, refresh_token: &str, client_id: &str, new: &IssuedTokens<'_>) -> Result<Refreshed> {
        let hash = hash_token(refresh_token);
        let Some(found) = sqlx::query("SELECT grant_id, tenant_id, is_current FROM argus_find_mcp_refresh($1)").bind(&hash).fetch_optional(self.pool()).await?
        else {
            return Ok(Refreshed::Invalid);
        };
        let (grant_id, tenant_id): (Uuid, Uuid) = (found.get("grant_id"), found.get("tenant_id"));
        let mut tx = self.tenant_tx(tenant_id).await?;
        // The row lock serializes two refreshes of one grant: the second one sees the token
        // already replaced and is treated as reuse.
        let Some(row) = sqlx::query(
            "SELECT g.project_id, g.scope, g.client_id, g.refresh_hash, g.revoked_at IS NULL AS live, g.refresh_expires_at > now() AS fresh,
                    EXISTS (SELECT 1 FROM memberships m WHERE m.tenant_id = g.tenant_id AND m.user_id = g.user_id) AS member
             FROM mcp_grants g WHERE g.id = $1 FOR UPDATE",
        )
        .bind(grant_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(Refreshed::Invalid);
        };
        let project_id: Uuid = row.get("project_id");
        let live: bool = row.get("live");
        if row.get::<Vec<u8>, _>("refresh_hash") != hash {
            if live {
                sqlx::query("UPDATE mcp_grants SET revoked_at = now(), revoked_by = 'refresh_token_reuse' WHERE id = $1")
                    .bind(grant_id)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                return Ok(Refreshed::Reused { grant_id, tenant_id, project_id });
            }
            return Ok(Refreshed::Invalid);
        }
        if !live || !row.get::<bool, _>("fresh") || !row.get::<bool, _>("member") || row.get::<String, _>("client_id") != client_id {
            return Ok(Refreshed::Invalid);
        }
        sqlx::query(
            "UPDATE mcp_grants SET previous_refresh_hash = refresh_hash, refresh_hash = $2, refresh_expires_at = $3, last_used_at = now() WHERE id = $1",
        )
        .bind(grant_id)
        .bind(hash_token(new.refresh_token))
        .bind(new.refresh_expires_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM mcp_access_tokens WHERE grant_id = $1 AND expires_at <= now()").bind(grant_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO mcp_access_tokens (token_hash, grant_id, tenant_id, expires_at) VALUES ($1, $2, $3, $4)")
            .bind(hash_token(new.access_token))
            .bind(grant_id)
            .bind(tenant_id)
            .bind(new.access_expires_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Refreshed::Rotated { grant_id, tenant_id, project_id, scope: row.get("scope") })
    }

    /// Revokes a grant of `project_id`. Returns false when there is no live grant with that id.
    pub async fn revoke_mcp_grant(&self, tenant_id: Uuid, project_id: Uuid, grant_id: Uuid, by: &str) -> Result<bool> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let n = sqlx::query("UPDATE mcp_grants SET revoked_at = now(), revoked_by = $3 WHERE id = $1 AND project_id = $2 AND revoked_at IS NULL")
            .bind(grant_id)
            .bind(project_id)
            .bind(by)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        // Only the tokens of the grant just revoked: an id of another project's grant (same
        // tenant, so visible under the policy) must change nothing.
        if n > 0 {
            sqlx::query("DELETE FROM mcp_access_tokens WHERE grant_id = $1").bind(grant_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(n > 0)
    }

    /// RFC 7009: revokes the grant an access or refresh token of `client_id` belongs to.
    /// Returns the grant when one was revoked.
    pub async fn revoke_mcp_token(&self, token: &str, client_id: &str) -> Result<Option<(Uuid, Uuid, Uuid)>> {
        let hash = hash_token(token);
        let found = match self.resolve_mcp_access(token).await? {
            Some(a) => Some((a.grant_id, a.tenant_id)),
            None => sqlx::query("SELECT grant_id, tenant_id FROM argus_find_mcp_refresh($1)")
                .bind(&hash)
                .fetch_optional(self.pool())
                .await?
                .map(|r| (r.get("grant_id"), r.get("tenant_id"))),
        };
        let Some((grant_id, tenant_id)) = found else { return Ok(None) };
        let mut tx = self.tenant_tx(tenant_id).await?;
        let row = sqlx::query(
            "UPDATE mcp_grants SET revoked_at = now(), revoked_by = 'client' WHERE id = $1 AND client_id = $2 AND revoked_at IS NULL RETURNING project_id",
        )
        .bind(grant_id)
        .bind(client_id)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM mcp_access_tokens WHERE grant_id = $1 AND EXISTS (SELECT 1 FROM mcp_grants WHERE id = $1 AND revoked_at IS NOT NULL)")
            .bind(grant_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(row.map(|r| (grant_id, tenant_id, r.get("project_id"))))
    }

    /// Records use of a grant, at most once a minute.
    pub async fn touch_mcp_grant(&self, tenant_id: Uuid, grant_id: Uuid) -> Result<()> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        sqlx::query("UPDATE mcp_grants SET last_used_at = now() WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')")
            .bind(grant_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The connections of a project, newest first (revoked ones included).
    pub async fn list_mcp_grants(&self, tenant_id: Uuid, project_id: Uuid) -> Result<Vec<GrantRow>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let rows = sqlx::query(
            "SELECT g.id, u.email, g.client_id, g.client_name, g.redirect_uri, g.scope, g.created_at, g.last_used_at, g.revoked_at, g.revoked_by
             FROM mcp_grants g JOIN users u ON u.id = g.user_id WHERE g.project_id = $1 ORDER BY g.created_at DESC LIMIT 500",
        )
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows
            .iter()
            .map(|r| GrantRow {
                id: r.get("id"),
                user_email: r.get("email"),
                client_id: r.get("client_id"),
                client_name: r.get("client_name"),
                redirect_uri: r.get("redirect_uri"),
                scope: r.get("scope"),
                created_at: r.get("created_at"),
                last_used_at: r.get("last_used_at"),
                revoked_at: r.get("revoked_at"),
                revoked_by: r.get("revoked_by"),
            })
            .collect())
    }
}
