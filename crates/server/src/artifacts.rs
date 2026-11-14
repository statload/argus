//! Artifact upload API (artifacts-v1). Upload credential only; never the public ingest key.

use argus_domain::artifact::{ArtifactKind, Manifest};
use argus_domain::limits;
use argus_storage_postgres::artifacts::{self as store, CreateOutcome, SetView, VerifiedDebugId};
use argus_storage_postgres::auth::{KeyKind, ResolvedKey};
use argus_storage_postgres::errors::enqueue_reprocess_for_keys;
use argus_symbolication::artifact_check::{self, Checked};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};

async fn upload_key(state: &SharedState, headers: &HeaderMap) -> ApiResult<(ResolvedKey, Uuid)> {
    let key = auth::require_key(state, auth::bearer(headers), &[KeyKind::Upload, KeyKind::Admin]).await?;
    let project_id = key.project_id.ok_or_else(|| ApiError::forbidden("key is not bound to a project"))?;
    Ok((key, project_id))
}

fn set_json(set: &SetView) -> Value {
    serde_json::to_value(set).unwrap_or(Value::Null)
}

pub async fn create_set(State(state): State<SharedState>, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let (key, project_id) = upload_key(&state, &headers).await?;
    let manifest: Manifest = serde_json::from_slice(&body).map_err(|e| ApiError::bad_request("invalid_manifest", e.to_string()))?;
    let manifest = manifest.normalize().map_err(|e| ApiError::bad_request("invalid_manifest", e))?;

    let mut tx = state.db.tenant_tx(key.tenant_id).await?;
    let outcome = store::create_set(&mut tx, key.tenant_id, project_id, &manifest).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    Ok(match outcome {
        CreateOutcome::Created(set) => {
            state.metrics.inc("argus_artifact_sets_total{result=\"created\"}");
            // Artifacts decide which source lines every later event shows: who registered a set is on record.
            let detail = json!({ "platform": set.platform, "release": set.release, "files": set.files.len() });
            state.db.audit(key.tenant_id, Some(project_id), &format!("key:{}", key.key_id), "artifact_set.create", Some(&set.artifact_set_id), detail).await?;
            (StatusCode::CREATED, Json(set_json(&set))).into_response()
        }
        CreateOutcome::Existing(set) => (StatusCode::OK, Json(set_json(&set))).into_response(),
        CreateOutcome::Conflict => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "manifest_conflict",
                "an artifact set with this id exists with a different manifest; artifact sets are immutable",
            ));
        }
    })
}

pub async fn get_set(State(state): State<SharedState>, Path(set_id): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let (key, project_id) = upload_key(&state, &headers).await?;
    let mut tx = state.db.tenant_tx(key.tenant_id).await?;
    let set = store::get_set(&mut tx, project_id, &set_id).await?.ok_or_else(|| ApiError::not_found("artifact set"))?;
    Ok(Json(set_json(&set)))
}

pub async fn finalize(State(state): State<SharedState>, Path(set_id): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let (key, project_id) = upload_key(&state, &headers).await?;
    let mut tx = state.db.tenant_tx(key.tenant_id).await?;
    let set = store::get_set(&mut tx, project_id, &set_id).await?.ok_or_else(|| ApiError::not_found("artifact set"))?;
    let Some(keys) = store::finalize_set(&mut tx, &set).await? else {
        return Err(ApiError::new(StatusCode::CONFLICT, "not_ready", "every file must be uploaded and valid before finalize").with_extra(set_json(&set)));
    };
    // Events that arrived before their artifacts are parked on these keys; wake them up in the
    // same transaction that makes the set `ready`.
    let reprocess = enqueue_reprocess_for_keys(&mut tx, key.tenant_id, project_id, &keys).await?;
    let was_ready = set.status == "ready";
    let set = store::get_set(&mut tx, project_id, &set_id).await?.ok_or_else(|| ApiError::not_found("artifact set"))?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    if !was_ready {
        let detail = json!({ "reprocess_queued": reprocess });
        state.db.audit(key.tenant_id, Some(project_id), &format!("key:{}", key.key_id), "artifact_set.finalize", Some(&set.artifact_set_id), detail).await?;
    }
    state.metrics.inc("argus_artifact_sets_total{result=\"ready\"}");
    state.metrics.add("argus_reprocess_jobs_total", reprocess);
    let mut out = set_json(&set);
    out["reprocess_queued"] = json!(reprocess);
    Ok(Json(out))
}

/// Validates an uploaded artifact: in a time-limited child process when configured, otherwise on
/// the blocking pool. `Err(String)` is a validation verdict; `ApiError` is an internal failure.
async fn check_artifact(state: &SharedState, kind: ArtifactKind, path: PathBuf, declared_debug_id: Option<String>) -> ApiResult<Result<Checked, String>> {
    let internal = |e: String| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e);
    let Some(exe) = &state.config.artifact_checker else {
        return tokio::task::spawn_blocking(move || artifact_check::check(kind, &path, declared_debug_id.as_deref()))
            .await
            .map_err(|e| internal(e.to_string()));
    };
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("check-artifact").arg("--kind").arg(kind.as_str()).arg("--path").arg(&path);
    if let Some(id) = &declared_debug_id {
        cmd.arg("--debug-id").arg(id);
    }
    // The child gets no credentials: it only needs the file.
    cmd.env_clear().stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| internal(format!("cannot start artifact checker: {e}")))?;
    let limit = std::time::Duration::from_secs(state.config.artifact_check_timeout_secs);
    let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
        // Dropping the future kills the child (kill_on_drop).
        Err(_) => return Ok(Err(format!("artifact validation exceeded {} s and was aborted", limit.as_secs()))),
        Ok(Err(e)) => return Err(internal(e.to_string())),
        Ok(Ok(o)) => o,
    };
    match serde_json::from_slice::<Result<Checked, String>>(&output.stdout) {
        Ok(verdict) => Ok(verdict),
        // Crash, OOM kill or abort inside a parser: the file is rejected, the server is unaffected.
        Err(_) => Ok(Err(format!("artifact validation process failed ({})", output.status))),
    }
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        // Removed on every exit path; a successful upload has already renamed it away.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Hashes (and, for gzip uploads, inflates) a spooled upload under the artifact size cap.
fn finish_upload(raw: PathBuf, gzip: bool, out: PathBuf) -> Result<(String, u64, PathBuf), String> {
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    let mut input: Box<dyn Read> = {
        let f = std::fs::File::open(&raw).map_err(|e| e.to_string())?;
        if gzip { Box::new(flate2::read::GzDecoder::new(f)) } else { Box::new(f) }
    };
    let mut writer = if gzip { Some(std::fs::File::create(&out).map_err(|e| e.to_string())?) } else { None };
    loop {
        let n = input.read(&mut buf).map_err(|e| format!("upload body does not decode: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limits::MAX_ARTIFACT_BYTES {
            return Err(format!("too_large: artifact exceeds {} bytes after decompression", limits::MAX_ARTIFACT_BYTES));
        }
        hasher.update(&buf[..n]);
        if let Some(w) = &mut writer {
            w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
    }
    if let Some(w) = &mut writer {
        w.sync_all().map_err(|e| e.to_string())?;
    }
    Ok((hex::encode(hasher.finalize()), total, if gzip { out } else { raw }))
}

pub async fn put_file(
    State(state): State<SharedState>,
    Path((set_id, sha256)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    let (key, project_id) = upload_key(&state, &headers).await?;
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::bad_request("invalid_sha256", "path sha256 must be 64 hex characters"));
    }
    let gzip = match headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(str::trim) {
        None | Some("") | Some("identity") => false,
        Some("gzip") => true,
        Some(other) => {
            return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_encoding", format!("content-encoding {other:?} is not accepted")));
        }
    };

    // The manifest must already promise this blob; nothing is spooled for unknown files.
    let (set_uuid, targets) = {
        let mut tx = state.db.tenant_tx(key.tenant_id).await?;
        let set = store::get_set(&mut tx, project_id, &set_id).await?.ok_or_else(|| ApiError::not_found("artifact set"))?;
        let targets = store::artifacts_in_set_by_sha(&mut tx, set.id, &sha256).await?;
        (set.id, targets)
    };
    if targets.is_empty() {
        return Err(ApiError::not_found("file with this sha256 in the manifest"));
    }
    if targets.iter().all(|t| t.state == "uploaded") {
        return Ok(Json(json!({ "sha256": sha256, "state": "uploaded", "deduplicated": true })));
    }

    // Spool the wire bytes with a hard cap, then hash/inflate off the async runtime.
    let raw_path = state.blobs.temp_path();
    let _raw_guard = TempFile(raw_path.clone());
    let mut file = tokio::fs::File::create(&raw_path).await?;
    let mut stream = body.into_data_stream();
    let mut wire = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::bad_request("upload_interrupted", e.to_string()))?;
        wire += chunk.len() as u64;
        if wire > limits::MAX_ARTIFACT_BYTES {
            return Err(ApiError::too_large(format!("artifact exceeds {} bytes", limits::MAX_ARTIFACT_BYTES)));
        }
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    drop(file);

    let inflated_path = state.blobs.temp_path();
    let _inflated_guard = TempFile(inflated_path.clone());
    let (actual_sha, size, content_path) = tokio::task::spawn_blocking({
        let raw = raw_path.clone();
        let out = inflated_path.clone();
        move || finish_upload(raw, gzip, out)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?
    .map_err(|e| if e.starts_with("too_large") { ApiError::too_large(e) } else { ApiError::bad_request("bad_upload", e) })?;

    let unprocessable = |code: &'static str, msg: String| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, code, msg);
    if actual_sha != sha256 {
        return Err(unprocessable("hash_mismatch", format!("body hashes to {actual_sha}, not {sha256}")));
    }
    if targets.iter().any(|t| t.size as u64 != size) {
        return Err(unprocessable("size_mismatch", format!("body is {size} bytes, manifest declares {}", targets[0].size)));
    }

    // Validate per declared kind. Parsing untrusted artifacts is CPU-heavy: blocking pool.
    let mut verdicts = Vec::with_capacity(targets.len());
    for t in &targets {
        let kind = ArtifactKind::parse(&t.kind).ok_or_else(|| unprocessable("invalid_kind", t.kind.clone()))?;
        let path = content_path.clone();
        let declared_js = t.debug_id.clone();
        let checked = check_artifact(&state, kind, path, declared_js).await?;
        let verdict = checked.and_then(|c| {
            // Declared native ids must really be inside the file.
            let missing: Vec<&str> = t.debug_ids.iter().filter(|d| !c.debug_ids.iter().any(|(id, _)| *id == d.debug_id)).map(|d| d.debug_id.as_str()).collect();
            if missing.is_empty() { Ok(c) } else { Err(format!("debug_id_mismatch: declared but not found in file: {}", missing.join(", "))) }
        });
        verdicts.push((t, verdict));
    }

    let all_ok = verdicts.iter().all(|(_, v)| v.is_ok());
    let mut tx = state.db.tenant_tx(key.tenant_id).await?;
    // The project's artifact storage quota (docs/adr/0034 §3): room is made, by evicting the
    // oldest builds, before the bytes go into the store; the quota lock is held to the commit.
    let mut room = None;
    if all_ok {
        let stored = argus_storage_postgres::quota::get_ingest_settings(&mut tx, project_id).await?;
        let q = argus_domain::artifact_quota::quota_of_ingest_settings(stored.as_ref());
        let quota_bytes = i64::try_from(q.quota_bytes).unwrap_or(i64::MAX);
        let r = store::make_room(&mut tx, project_id, set_uuid, &sha256, size as i64, quota_bytes, q.protect_active_days as i32).await?;
        if !r.fits {
            tx.rollback().await.map_err(argus_storage_postgres::StorageError::from)?;
            state.metrics.inc("argus_artifact_files_total{result=\"over_quota\"}");
            return Err(ApiError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "artifact_quota_exceeded",
                format!(
                    "this file ({size} bytes) does not fit the project's artifact storage quota of {quota_bytes} bytes even after evicting every other build; raise artifact_storage.quota_bytes in the project's ingest settings"
                ),
            )
            .with_extra(json!({ "storage": { "quota_bytes": quota_bytes, "used_bytes": r.used_before, "incoming_bytes": r.incoming_bytes } })));
        }
        state.blobs.put_file(key.tenant_id, project_id, &sha256, &content_path).await?;
        room = Some(r);
    }
    let mut first_error = None;
    for (t, verdict) in &verdicts {
        match verdict {
            Ok(c) if all_ok => {
                let ids: Vec<VerifiedDebugId> = c.debug_ids.iter().map(|(id, arch)| VerifiedDebugId { debug_id: id.clone(), arch: arch.clone() }).collect();
                store::mark_uploaded(&mut tx, key.tenant_id, project_id, t.id, c.meta.clone(), &ids).await?;
            }
            Ok(_) => {}
            Err(e) => {
                store::mark_invalid(&mut tx, t.id, e).await?;
                first_error.get_or_insert_with(|| e.clone());
            }
        }
    }
    if all_ok {
        store::record_blob(&mut tx, key.tenant_id, project_id, &sha256, size as i64).await?;
    }
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;

    // The evicted builds' bytes leave the store once the database says so. A file that cannot be
    // removed is left behind (the disk keeps it; the quota no longer counts it) and logged.
    let mut evicted = Value::Null;
    let mut storage = Value::Null;
    if let Some(r) = &room {
        for sha in &r.freed_blobs {
            if let Err(e) = state.blobs.delete(key.tenant_id, project_id, sha).await {
                tracing::error!(%project_id, sha256 = %sha, error = %e, "an evicted artifact file could not be removed from the blob store");
            }
        }
        if !r.evicted.is_empty() {
            state.metrics.add("argus_artifact_sets_evicted_total", r.evicted.len() as u64);
            let detail = json!({ "evicted": r.evicted, "quota_bytes": r.quota_bytes, "used_after": r.used_after });
            state.db.audit(key.tenant_id, Some(project_id), &format!("key:{}", key.key_id), "artifact_set.evict", Some(&set_id), detail).await?;
        }
        evicted = json!(r.evicted);
        storage = json!({ "quota_bytes": r.quota_bytes, "used_bytes": r.used_after, "added_bytes": r.incoming_bytes });
    }

    if let Some(e) = first_error {
        state.metrics.inc("argus_artifact_files_total{result=\"invalid\"}");
        let code = if e.starts_with("debug_id_mismatch") {
            "debug_id_mismatch"
        } else if e.starts_with("unsupported_mapping") {
            "unsupported_mapping"
        } else {
            "invalid_artifact"
        };
        return Err(unprocessable(code, e));
    }
    state.metrics.inc("argus_artifact_files_total{result=\"uploaded\"}");
    Ok(Json(json!({ "sha256": sha256, "size": size, "state": "uploaded", "storage": storage, "evicted": evicted })))
}
