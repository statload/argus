//! The artifact lookups of symbolication, shared by the worker (every error event) and the
//! server's `resolve-check` (docs/adr/0038): one place decides which stored artifact answers an
//! [`ArtifactRequest`], so the check proves exactly what the worker will do with a real error.

use argus_blobstore::BlobStore;
use argus_domain::artifact::ArtifactKind;
use argus_storage_postgres::Db;
use argus_storage_postgres::artifacts::{self, Lookup};
use argus_symbolication::{ArtifactRequest, Resolution};
use std::collections::HashMap;
use uuid::Uuid;

async fn to_resolution(blobs: &BlobStore, tenant_id: Uuid, project_id: Uuid, lookup: Lookup) -> anyhow::Result<Resolution> {
    Ok(match lookup {
        Lookup::Found(a) => match blobs.local_path(tenant_id, project_id, &a.sha256).await? {
            Some(path) => Resolution::Found { path, sha256: a.sha256, bundle_path: None },
            // Metadata says ready but the bytes are gone: never pretend, never guess.
            None => Resolution::Invalid("artifact metadata exists but its blob is missing from the store".into()),
        },
        Lookup::Missing => Resolution::Missing,
        Lookup::NotReady => Resolution::NotReady,
        Lookup::Invalid(d) => Resolution::Invalid(d),
    })
}

/// `Some(reason)` when the set exists for another mobile platform than the event's: its map or
/// mapping describes a different binary, so using it would print wrong source lines.
pub fn platform_mismatch(event_platform: Option<&str>, set_platform: Option<&str>, set: &str) -> Option<String> {
    let mobile = |p: &str| p == "ios" || p == "android";
    match (event_platform, set_platform) {
        (Some(e), Some(s)) if mobile(e) && mobile(s) && e != s => Some(format!("wrong_platform: artifact set {set} is for {s}, the event is from {e}")),
        _ => None,
    }
}

/// Looks up every request of one event in the project's artifacts.
pub async fn resolve(
    db: &Db,
    blobs: &BlobStore,
    tenant_id: Uuid,
    project_id: Uuid,
    requests: &[ArtifactRequest],
    event_platform: Option<&str>,
) -> anyhow::Result<HashMap<ArtifactRequest, Resolution>> {
    let mut out = HashMap::with_capacity(requests.len());
    if requests.is_empty() {
        return Ok(out);
    }
    let mut tx = db.tenant_tx(tenant_id).await?;
    for req in requests {
        if let ArtifactRequest::JsMap { artifact_set_id, .. } | ArtifactRequest::Proguard { artifact_set_id } = req {
            let set_platform = artifacts::set_platform(&mut tx, project_id, artifact_set_id).await?;
            if let Some(reason) = platform_mismatch(event_platform, set_platform.as_deref(), artifact_set_id) {
                out.insert(req.clone(), Resolution::Invalid(reason));
                continue;
            }
        }
        let resolution = match req {
            ArtifactRequest::JsMap { artifact_set_id, file, debug_id } => {
                let candidates = argus_symbolication::js_file_candidates(file);
                let lookup = artifacts::lookup_js_map(&mut tx, project_id, artifact_set_id, &candidates, debug_id.as_deref()).await?;
                let mut res = to_resolution(blobs, tenant_id, project_id, lookup).await?;
                if let Resolution::Found { bundle_path, .. } = &mut res {
                    // Optional companion bundle: lets regular source maps name enclosing functions.
                    for c in &candidates {
                        if let Lookup::Found(b) = artifacts::lookup_js_bundle(&mut tx, project_id, artifact_set_id, c).await? {
                            *bundle_path = blobs.local_path(tenant_id, project_id, &b.sha256).await?;
                            break;
                        }
                    }
                }
                res
            }
            ArtifactRequest::Native { debug_id } => {
                let lookup = artifacts::lookup_debug_id(&mut tx, project_id, debug_id).await?;
                to_resolution(blobs, tenant_id, project_id, lookup).await?
            }
            ArtifactRequest::Proguard { artifact_set_id } => {
                let lookup = artifacts::lookup_kind_in_set(&mut tx, project_id, artifact_set_id, ArtifactKind::Proguard).await?;
                to_resolution(blobs, tenant_id, project_id, lookup).await?
            }
        };
        out.insert(req.clone(), resolution);
    }
    tx.commit().await?;
    Ok(out)
}
