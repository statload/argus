//! Private, content-addressed artifact blob store.
//!
//! The filesystem adapter is the Lite/dev backend. Keys are derived only from server-verified
//! values (tenant, project, SHA-256), never from client supplied names, so there is no path
//! traversal surface. An S3-compatible adapter slots in behind the same four operations.

use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl BlobStore {
    pub async fn open_fs(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        tokio::fs::create_dir_all(root.join("tmp")).await?;
        tokio::fs::create_dir_all(root.join("blobs")).await?;
        Ok(BlobStore { root })
    }

    fn path_of(&self, tenant_id: Uuid, project_id: Uuid, sha256: &str) -> io::Result<PathBuf> {
        if !is_sha256(sha256) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "blob key must be a lowercase sha256"));
        }
        Ok(self.root.join("blobs").join(tenant_id.to_string()).join(project_id.to_string()).join(&sha256[..2]).join(sha256))
    }

    /// A fresh temp file path on the same filesystem as the store (so `put_file` can rename).
    pub fn temp_path(&self) -> PathBuf {
        self.root.join("tmp").join(format!("{}.part", Uuid::new_v4().simple()))
    }

    /// Moves a fully written, verified temp file into the store. Idempotent.
    pub async fn put_file(&self, tenant_id: Uuid, project_id: Uuid, sha256: &str, temp: &Path) -> io::Result<()> {
        let dest = self.path_of(tenant_id, project_id, sha256)?;
        if tokio::fs::try_exists(&dest).await? {
            let _ = tokio::fs::remove_file(temp).await;
            return Ok(());
        }
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::rename(temp, &dest).await
    }

    pub async fn exists(&self, tenant_id: Uuid, project_id: Uuid, sha256: &str) -> io::Result<bool> {
        tokio::fs::try_exists(self.path_of(tenant_id, project_id, sha256)?).await
    }

    /// Local path of a blob for memory-mapped parsing. (A remote adapter downloads into a
    /// bounded local cache and returns that path.)
    pub async fn local_path(&self, tenant_id: Uuid, project_id: Uuid, sha256: &str) -> io::Result<Option<PathBuf>> {
        let p = self.path_of(tenant_id, project_id, sha256)?;
        Ok(tokio::fs::try_exists(&p).await?.then_some(p))
    }

    pub async fn delete(&self, tenant_id: Uuid, project_id: Uuid, sha256: &str) -> io::Result<()> {
        match tokio::fs::remove_file(self.path_of(tenant_id, project_id, sha256)?).await {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Directory for derived, re-creatable caches (symcaches).
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Removes temp files left behind by crashed uploads.
    pub async fn sweep_temp(&self, older_than: std::time::Duration) -> io::Result<u64> {
        let mut removed = 0;
        let mut dir = tokio::fs::read_dir(self.root.join("tmp")).await?;
        while let Some(entry) = dir.next_entry().await? {
            let age = entry.metadata().await.ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > older_than) && tokio::fs::remove_file(entry.path()).await.is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}
