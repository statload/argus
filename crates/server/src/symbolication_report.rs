//! Artifact diagnosis report: for one event (or an issue's newest event) every identity the
//! resolver looks up, what the worker found when it processed the event, what the artifact store
//! holds for that identity now, why a candidate does not apply and what would fix it.
//!
//! The identities are recomputed with the worker's own code (`argus_symbolication::normalize` +
//! `plan`), so the report cannot disagree with the resolver about WHAT is looked up. Read only.
//!
//! `GET /api/v1/projects/{project}/events/{event_id}/symbolication`
//! `GET /api/v1/projects/{project}/issues/{issue}/symbolication`   (the issue's newest event)

use argus_domain::wire::{Event, StackFormat};
use argus_storage_postgres::Tx;
use argus_storage_postgres::artifacts::{self, SetView};
use argus_storage_postgres::query as q;
use argus_symbolication::ArtifactRequest;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, UNTRUSTED_NOTICE, load_issue};

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/events/{event_id}/symbolication", get(event_report))
        .route("/projects/{project}/issues/{issue}/symbolication", get(issue_report))
}

async fn event_report(State(state): State<SharedState>, Path((project, event_id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let ctx = ReadCtx::new(&state.db, &access.project);
    let event_id = Uuid::parse_str(&event_id).map_err(|_| ApiError::not_found("event"))?;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let data = report(&mut tx, ctx.project.id, event_id).await?;
    Ok(envelope(data, &ctx.project.slug).into_json())
}

async fn issue_report(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let ctx = ReadCtx::new(&state.db, &access.project);
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, ctx.project.id, &issue).await?;
    let newest = q::issue_events(&mut tx, ctx.project.id, issue_id, None, 1).await?;
    let Some((_, _, event_id)) = newest.into_iter().next() else { return Err(ApiError::not_found("event of this issue")) };
    let mut data = report(&mut tx, ctx.project.id, event_id).await?;
    data["issue_id"] = json!(issue_id);
    Ok(envelope(data, &ctx.project.slug).into_json())
}

fn envelope(data: Value, slug: &str) -> Envelope {
    let mut env = Envelope::new(data);
    if let Some(id) = env.data["event_id"].as_str() {
        env.evidence_refs.push(format!("event:{id}"));
    }
    for l in env.data["lookups"].as_array().cloned().unwrap_or_default() {
        if let Some(set) = l["identity"]["artifact_set_id"].as_str() {
            let r = format!("artifact_set:{set}");
            if !env.evidence_refs.contains(&r) {
                env.evidence_refs.push(r);
            }
        }
    }
    env.coverage = json!({ "lookups": env.data["lookups"].as_array().map_or(0, Vec::len), "event": format!("/api/v1/projects/{slug}/events/{}", env.data["event_id"].as_str().unwrap_or("")) });
    env.warnings.push(UNTRUSTED_NOTICE.into());
    env
}

/// What a stored rejection detail means (artifact_check / the upload path / the worker).
pub fn classify_detail(detail: &str) -> &'static str {
    let d = detail.to_ascii_lowercase();
    if d.starts_with("wrong_platform") {
        "wrong_platform"
    } else if d.contains("debug_id_mismatch") {
        "wrong_id"
    } else if d.contains("maximum parseable size") || d.contains("too_large") || d.contains("exceeds") {
        "too_large"
    } else if d.contains("exceeded") && d.contains("aborted") {
        "timed_out"
    } else if d.contains("unsupported_mapping") || d.contains("not a supported debug file") {
        "unsupported"
    } else if d.contains("blob is missing") {
        "blob_missing"
    } else {
        "corrupt"
    }
}

fn fix_for(reason: &str, kind: &str, platform: Option<&str>) -> String {
    let mobile = matches!(platform, Some("ios") | Some("android"));
    match reason {
        "resolved" => String::new(),
        "no_artifact_set_id" => if mobile {
            "The event carries no artifact_set_id: the app was built without the @getargus/expo build step (uploadSymbols) or an OTA bundle was exported without an id. Rebuild with the plugin, publish updates with `argus-build eas-update`.".into()
        } else if platform == Some("node") {
            "The event carries no artifact_set_id and its frames come from build output (a bundle or compiled files): start Node with --enable-source-maps (the process maps its frames, nothing to upload), or wrap the build with withArgus (@getargus/build-tools) and pass the build's id as `artifactSetId` to init.".into()
        } else {
            "The event carries no artifact_set_id: wrap the bundler config with withArgus (@getargus/build-tools) so the build's id is compiled in.".into()
        },
        "not_uploaded" => match (kind, platform) {
            ("native_symbols", Some("ios")) => "Upload the dSYM of exactly this build: the Xcode phase does it on a Release build when ARGUS_URL and ARGUS_UPLOAD_KEY are set (see the build log line `[argus] iOS build identity`); afterwards `argus-build retry-upload --platform ios`. Waiting events are reprocessed on upload.".into(),
            ("native_symbols", _) => "Upload the unstripped .so of exactly this build (argus-build gradle uploads merged_native_libs; ARGUS_NATIVE_LIBS=all includes stripped ones). Waiting events are reprocessed on upload.".into(),
            _ if mobile => "Nothing was uploaded under this id: the build step could not upload (missing ARGUS_URL / ARGUS_UPLOAD_KEY, network). `argus-build retry-upload --platform <p>` from the build machine, or ARGUS_SYMBOL_UPLOAD=required to fail such builds. Waiting events are reprocessed on upload.".into(),
            _ => "Upload the build's source maps under the id the app reports (`argus-build upload …`). Waiting events are reprocessed on upload.".into(),
        },
        "wrong_id" => "Symbols for this binary were uploaded, but for another build (different UUID / build id). Upload the files of the build that produced this crash; symbols are never matched to a nearest build.".into(),
        "wrong_platform" => "This artifact set belongs to the other platform. Give each platform its own id (ARGUS_ARTIFACT_SET_ID_IOS / _ANDROID, never one shared ARGUS_ARTIFACT_SET_ID).".into(),
        "not_ready" => "The set exists but is not finalized (an upload is in progress or stopped half-way): run the upload again; it is idempotent.".into(),
        "file_not_in_set" => "The set is ready but has no map for the file the frame names. Upload the map of that bundle in a NEW set (sets are immutable) and build with that id, or check --url-prefix / strip prefix.".into(),
        "no_mapping" => "No R8 mapping in this set (nor in its parent). An OTA set needs --android-parent-set-id <native build set>; a native build needs build/outputs/mapping/<variant>/mapping.txt (uploaded by argus-build gradle when R8 is on).".into(),
        "too_large" => "The artifact is over the parse limit and was rejected; split the bundle or raise the server limit (MAX_ARTIFACT_BYTES / in-memory parse limit).".into(),
        "timed_out" => "Validation exceeded the server's time limit and was aborted (artifact_check_timeout_secs); a pathological file. Re-generate it; if it is legitimate, raise the limit.".into(),
        "unsupported" => "The format is not supported (or the mapping lacks line information): build with line numbers kept (R8: -keepattributes LineNumberTable,SourceFile).".into(),
        "blob_missing" => "The metadata exists but the stored bytes are gone (data directory lost?): upload the set again under a new id.".into(),
        "evicted_by_quota" => "The project's artifact storage quota evicted this build (oldest builds go first, those of releases without recent events before the others). Run the build's upload again (the same set id is accepted again; `argus-build retry-upload`), or raise artifact_storage.quota_bytes in the project's ingest settings. Waiting events are reprocessed on upload.".into(),
        _ => "The artifact matched by identity but does not parse: it is corrupt or not what its name says. Re-upload the file the build produced.".into(),
    }
}

fn explain(reason: &str) -> &'static str {
    match reason {
        "resolved" => "an exact artifact is stored and ready",
        "no_artifact_set_id" => "the event carries no build identity",
        "not_uploaded" => "nothing with this identity was ever uploaded to this project",
        "wrong_id" => "the binary's symbols exist only for other builds",
        "wrong_platform" => "the artifact set is for the other mobile platform",
        "not_ready" => "the identity is known but its upload is not finalized",
        "file_not_in_set" => "the set exists but holds no map for this file",
        "no_mapping" => "the set holds no R8 mapping",
        "too_large" => "rejected: over the size limit",
        "timed_out" => "rejected: validation timed out",
        "unsupported" => "rejected: unsupported format",
        "blob_missing" => "the stored bytes are missing",
        "evicted_by_quota" => "evicted by quota: the project's artifact storage quota removed this build's files",
        _ => "rejected: does not parse (corrupt)",
    }
}

fn set_summary(set: &SetView) -> Value {
    json!({ "artifact_set_id": set.artifact_set_id, "status": set.status, "platform": set.platform, "release": set.release,
            "update_id": set.update_id, "is_embedded": set.is_embedded, "parent_artifact_set_id": set.parent_artifact_set_id, "created_at": set.created_at })
}

struct Now {
    reason: &'static str,
    found: Option<Value>,
    candidates: Vec<Value>,
    set: Option<Value>,
    detail: Option<String>,
}

impl Now {
    fn reason(reason: &'static str) -> Self {
        Now { reason, found: None, candidates: Vec::new(), set: None, detail: None }
    }
}

async fn diagnose_js(tx: &mut Tx, project_id: Uuid, platform: Option<&str>, set_id: &str, file: &str, debug_id: Option<&str>) -> ApiResult<Now> {
    let Some(set) = artifacts::get_set(tx, project_id, set_id).await? else { return Ok(Now::reason("not_uploaded")) };
    let mut now = Now::reason("resolved");
    now.set = Some(set_summary(&set));
    if let Some(reason) = mismatch(platform, &set) {
        now.reason = "wrong_platform";
        now.detail = Some(reason);
        return Ok(now);
    }
    let maps: Vec<_> = set.files.iter().filter(|f| f.kind == "sourcemap" || f.kind == "hermes_sourcemap").collect();
    let names = argus_symbolication::js_file_candidates(file);
    let hit = maps
        .iter()
        .find(|f| debug_id.is_some() && f.debug_id.as_deref() == debug_id)
        .or_else(|| names.iter().find_map(|n| maps.iter().find(|f| f.bundle_name.as_deref() == Some(n.as_str()))))
        .or(if maps.len() == 1 { maps.first() } else { None });
    now.candidates = maps.iter().take(10).map(|f| json!({ "name": f.name, "bundle_name": f.bundle_name, "state": f.state })).collect();
    let Some(f) = hit else {
        now.reason = if set.status == "ready" { "file_not_in_set" } else { "not_ready" };
        return Ok(now);
    };
    now.found = Some(
        json!({ "artifact_set_id": set.artifact_set_id, "name": f.name, "kind": f.kind, "bundle_name": f.bundle_name, "sha256": f.sha256, "state": f.state }),
    );
    if f.state == "invalid" {
        let d = f.detail.clone().unwrap_or_default();
        now.reason = classify_detail(&d);
        now.detail = Some(d);
    } else if f.state == "evicted" {
        now.reason = "evicted_by_quota";
        now.detail = f.detail.clone();
    } else if f.state != "uploaded" || set.status != "ready" {
        now.reason = "not_ready";
    }
    Ok(now)
}

pub(crate) fn mismatch(platform: Option<&str>, set: &SetView) -> Option<String> {
    let mobile = |p: &str| p == "ios" || p == "android";
    match platform {
        Some(e) if mobile(e) && mobile(&set.platform) && e != set.platform => {
            Some(format!("wrong_platform: artifact set {} is for {}, the event is from {e}", set.artifact_set_id, set.platform))
        }
        _ => None,
    }
}

async fn diagnose_native(tx: &mut Tx, project_id: Uuid, debug_id: &str, image: Option<&str>) -> ApiResult<Now> {
    let files = artifacts::native_files_with_id(tx, project_id, debug_id).await?;
    let ready = files.iter().find(|f| f.state == "uploaded" && f.set_status == "ready" && f.debug_ids.iter().any(|d| d == debug_id));
    let view = |f: &artifacts::NativeFileView| json!({ "artifact_set_id": f.artifact_set_id, "name": f.name, "kind": f.kind, "state": f.state, "debug_ids": f.debug_ids });
    if let Some(f) = ready {
        let mut now = Now::reason("resolved");
        now.found = Some(view(f));
        return Ok(now);
    }
    if let Some(f) = files.iter().find(|f| f.state == "invalid") {
        let d = f.detail.clone().unwrap_or_default();
        let mut now = Now::reason(classify_detail(&d));
        now.found = Some(view(f));
        now.detail = Some(d);
        return Ok(now);
    }
    if let Some(f) = files.iter().find(|f| f.state == "evicted") {
        let mut now = Now::reason("evicted_by_quota");
        now.found = Some(view(f));
        now.detail = f.detail.clone();
        return Ok(now);
    }
    if let Some(f) = files.first() {
        let mut now = Now::reason("not_ready");
        now.found = Some(view(f));
        return Ok(now);
    }
    // Same binary, other builds: the classic "dSYM of the wrong build" mistake.
    let binary = image.map(|i| i.rsplit('/').next().unwrap_or(i).to_string());
    let others = match &binary {
        Some(b) if !b.is_empty() => artifacts::native_files_named(tx, project_id, b).await?,
        _ => Vec::new(),
    };
    let mut now = Now::reason(if others.is_empty() { "not_uploaded" } else { "wrong_id" });
    now.candidates = others.iter().map(view).collect();
    Ok(now)
}

async fn diagnose_proguard(tx: &mut Tx, project_id: Uuid, platform: Option<&str>, set_id: &str) -> ApiResult<Now> {
    let mut current = set_id.to_string();
    let mut first: Option<SetView> = None;
    for _ in 0..4 {
        let Some(set) = artifacts::get_set(tx, project_id, &current).await? else { break };
        if let Some(reason) = mismatch(platform, &set) {
            let mut now = Now::reason("wrong_platform");
            now.set = Some(set_summary(&set));
            now.detail = Some(reason);
            return Ok(now);
        }
        if let Some(f) = set.files.iter().find(|f| f.kind == "proguard") {
            let mut now = Now::reason("resolved");
            now.set = Some(set_summary(first.as_ref().unwrap_or(&set)));
            now.found = Some(json!({ "artifact_set_id": set.artifact_set_id, "name": f.name, "kind": f.kind, "sha256": f.sha256, "state": f.state }));
            if f.state == "invalid" {
                let d = f.detail.clone().unwrap_or_default();
                now.reason = classify_detail(&d);
                now.detail = Some(d);
            } else if f.state == "evicted" {
                now.reason = "evicted_by_quota";
                now.detail = f.detail.clone();
            } else if f.state != "uploaded" || set.status != "ready" {
                now.reason = "not_ready";
            }
            return Ok(now);
        }
        let parent = set.parent_artifact_set_id.clone();
        first.get_or_insert(set);
        match parent {
            Some(p) => current = p,
            None => break,
        }
    }
    let Some(set) = first else { return Ok(Now::reason("not_uploaded")) };
    let mut now = Now::reason(if set.status == "ready" { "no_mapping" } else { "not_ready" });
    now.set = Some(set_summary(&set));
    Ok(now)
}

/// Why a Node error without an artifact set id has nothing to symbolicate.
pub(crate) const NODE_SOURCE_RUN: &str = "a Node process ran its source files directly (no bundle or compiled output among its frames), so no build produced source maps to upload; the frames are shown as reported";

/// Directories bundlers and compilers write to. A `.js` frame under one of them is build output.
const BUILD_OUTPUT_DIRS: &[&str] =
    &["dist", "build", "out", ".next", ".output", ".nuxt", ".svelte-kit", ".vercel", ".netlify", ".serverless", ".webpack", ".esbuild", ".wrangler"];

/// A Node runtime executing its own source (plain `node server.js`, `tsx` / `ts-node` on `.ts`
/// files) rather than a bundle or compiled `dist`: no build exists, so a missing artifact set id
/// is not a gap. Decided from what the Node SDK sends: `platform: "node"`, the stack's `premapped`
/// flag (already exempt before this is asked) and the in-app frame files. TypeScript files are
/// source wherever they live; a `.js` file is build output under a bundler / compiler output
/// directory, minified, or under a bundler scheme (`webpack://`). Any non-JS stack (Hermes, Java)
/// is not a Node source run. A bundle written next to the sources (`./server.js`) cannot be told
/// apart and counts as source.
pub(crate) fn node_runs_from_source(platform: Option<&str>, exceptions: &[argus_domain::wire::ExceptionValue]) -> bool {
    if platform != Some("node") {
        return false;
    }
    let library = |f: &str| f.contains("/node_modules/") || f.contains("\\node_modules\\") || f.starts_with("node:") || f.starts_with("internal/");
    let built = |f: &str| {
        let lower = f.to_ascii_lowercase();
        let (dirs, name) = lower.rsplit_once(['/', '\\']).unwrap_or(("", lower.as_str()));
        if [".ts", ".tsx", ".mts", ".cts"].iter().any(|e| name.ends_with(e)) && !name.ends_with(".d.ts") {
            return false;
        }
        lower.starts_with("webpack")
            || name.ends_with(".min.js")
            || name.contains(".bundle.")
            || dirs.split(['/', '\\']).any(|d| BUILD_OUTPUT_DIRS.contains(&d))
    };
    let mut stacks = exceptions.iter().filter_map(|e| e.stack.as_ref()).filter(|s| !s.premapped).peekable();
    stacks.peek().is_some()
        && stacks.all(|s| {
            s.format == StackFormat::Js
                && s.frames
                    .iter()
                    .filter_map(|f| f.file.as_deref().map(|file| (file, f.in_app)))
                    .all(|(file, in_app)| !in_app.unwrap_or(!library(file)) || !built(file))
        })
}

/// The report for one event. Exported for the MCP tool and tests.
pub async fn report(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> ApiResult<Value> {
    let data = q::get_event(tx, project_id, event_id).await?.ok_or_else(|| ApiError::not_found("event"))?;
    let derived = &data["derived"];
    let status = data["symbolication_status"].as_str().unwrap_or("pending").to_string();
    let event: Option<Event> = serde_json::from_value(data["raw"].clone()).ok();
    let mut out = json!({
        "event_id": event_id,
        "symbolication_status": status,
        "detail": derived["detail"],
        "derived_version": derived["derived_version"],
    });
    let Some(event) = event else {
        out["lookups"] = json!([]);
        out["summary"] = json!("the stored payload no longer matches the wire schema; it cannot be re-planned");
        return Ok(out);
    };
    let platform = event.platform.clone();
    out["platform"] = json!(platform);
    out["artifact_set_id"] = json!(event.artifact_set_id);
    let n = argus_symbolication::normalize(&event);
    let requests = argus_symbolication::plan(&event, &n);
    let at_processing: Vec<Value> = derived["artifacts"].as_array().cloned().unwrap_or_default();

    let mut lookups = Vec::new();
    // Stacks that need a build identity the event does not carry.
    let needs_set = n
        .exceptions
        .iter()
        .filter_map(|e| e.stack.as_ref())
        .any(|s| !s.premapped && matches!(s.format, StackFormat::Js | StackFormat::Hermes | StackFormat::Java));
    let source_run = needs_set && event.artifact_set_id.is_none() && node_runs_from_source(platform.as_deref(), &n.exceptions);
    if source_run {
        // Nothing was built, so there is nothing to upload: the frames are the code as it ran.
        out["artifacts_not_applicable"] = json!({ "reason": "node_source_run", "explanation": NODE_SOURCE_RUN });
    } else if needs_set && event.artifact_set_id.is_none() {
        lookups.push(json!({ "kind": "artifact_set", "identity": { "type": "artifact_set_id", "value": null },
            "now": { "reason": "no_artifact_set_id", "explanation": explain("no_artifact_set_id") }, "fix": fix_for("no_artifact_set_id", "sourcemap", platform.as_deref()) }));
    }
    for req in &requests {
        let (identity, now) = match req {
            ArtifactRequest::JsMap { artifact_set_id, file, debug_id } => (
                json!({ "type": "js_map", "artifact_set_id": artifact_set_id, "file": file, "debug_id": debug_id, "file_candidates": argus_symbolication::js_file_candidates(file) }),
                diagnose_js(tx, project_id, platform.as_deref(), artifact_set_id, file, debug_id.as_deref()).await?,
            ),
            ArtifactRequest::Native { debug_id } => {
                let image = n
                    .debug_images
                    .iter()
                    .find(|i| i.uuid.as_deref().or(i.build_id.as_deref()).map(argus_domain::normalize_debug_id).as_deref() == Some(debug_id.as_str()));
                let name = image.and_then(|i| i.name.clone());
                (
                    json!({ "type": if platform.as_deref() == Some("ios") { "macho_uuid" } else { "debug_id" }, "debug_id": debug_id, "image": name, "arch": image.and_then(|i| i.arch.clone()) }),
                    diagnose_native(tx, project_id, debug_id, name.as_deref()).await?,
                )
            }
            ArtifactRequest::Proguard { artifact_set_id } => (
                json!({ "type": "r8_mapping", "artifact_set_id": artifact_set_id }),
                diagnose_proguard(tx, project_id, platform.as_deref(), artifact_set_id).await?,
            ),
        };
        let label = req.label();
        let then = at_processing.iter().find(|a| a["request"].as_str() == Some(label.as_str())).cloned();
        let mut entry = json!({
            "kind": req.kind(),
            "identity": identity,
            "at_processing": then.map(|a| json!({ "resolution": a["resolution"], "detail": a["detail"], "sha256": a["sha256"] })),
            "now": { "reason": now.reason, "explanation": explain(now.reason), "found": now.found, "candidates": now.candidates, "set": now.set, "detail": now.detail },
            "fix": fix_for(now.reason, req.kind(), platform.as_deref()),
        });
        let then_resolved = entry["at_processing"]["resolution"] == "resolved";
        if now.reason == "resolved" && !then_resolved {
            entry["note"] = json!("the artifact arrived after this event was processed; the event is re-resolved when its set is finalized (see reprocess)");
        }
        lookups.push(entry);
    }

    // Where the event waits, and whether a re-resolution is queued.
    let (waits, queued) = artifacts::event_waits(tx, project_id, event_id).await?;
    out["reprocess"] = json!({ "waiting_on": waits, "queued": queued,
        "rule": "an event whose artifact is missing waits on its identity (set:<id> / debug:<id>); finalizing a set with that identity queues it again" });

    let unresolved: Vec<&Value> = lookups.iter().filter(|l| l["now"]["reason"] != "resolved").collect();
    out["summary"] = json!(if lookups.is_empty() && source_run {
        format!("nothing in this event needs an artifact: {NODE_SOURCE_RUN}")
    } else if lookups.is_empty() {
        "nothing in this event needs an artifact".to_string()
    } else if unresolved.is_empty() {
        format!("{} lookup(s), every one has an exact artifact", lookups.len())
    } else {
        format!(
            "{} of {} lookup(s) unresolved: {}",
            unresolved.len(),
            lookups.len(),
            unresolved.iter().map(|l| l["now"]["reason"].as_str().unwrap_or("?")).collect::<Vec<_>>().join(", ")
        )
    });
    out["frames"] = frame_counts(derived);
    out["lookups"] = Value::Array(lookups);
    Ok(out)
}

fn frame_counts(derived: &Value) -> Value {
    let mut counts = serde_json::Map::new();
    for f in derived["exceptions"].as_array().into_iter().flatten().flat_map(|e| e["frames"].as_array().into_iter().flatten()) {
        let s = f["status"].as_str().unwrap_or("unknown").to_string();
        let n = counts.get(&s).and_then(Value::as_u64).unwrap_or(0) + 1;
        counts.insert(s, json!(n));
    }
    Value::Object(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejection_details_map_to_reasons() {
        assert_eq!(classify_detail("debug_id_mismatch: declared but not found in file: ab"), "wrong_id");
        assert_eq!(classify_detail("file is 300000000 bytes; maximum parseable size for this kind is 268435456"), "too_large");
        assert_eq!(classify_detail("artifact validation exceeded 30 s and was aborted"), "timed_out");
        assert_eq!(classify_detail("unsupported_mapping: mapping has no line information"), "unsupported");
        assert_eq!(classify_detail("source map does not parse: expected value"), "corrupt");
        assert_eq!(classify_detail("wrong_platform: artifact set a is for android, the event is from ios"), "wrong_platform");
        assert_eq!(classify_detail("artifact metadata exists but its blob is missing from the store"), "blob_missing");
        for r in ["not_uploaded", "wrong_id", "wrong_platform", "not_ready", "file_not_in_set", "no_mapping", "too_large", "timed_out", "corrupt"] {
            assert!(!fix_for(r, "sourcemap", Some("ios")).is_empty(), "{r} has a fix");
        }
    }

    fn js(premapped: bool, files: &[(&str, Option<bool>)]) -> Vec<argus_domain::wire::ExceptionValue> {
        use argus_domain::wire::{ExceptionValue, Frame, Stack};
        let frames =
            files.iter().map(|(f, in_app)| Frame { file: Some((*f).into()), line: Some(10), column: Some(5), in_app: *in_app, ..Default::default() }).collect();
        vec![ExceptionValue {
            ty: Some("Error".into()),
            message: Some("boom".into()),
            stack: Some(Stack { format: StackFormat::Js, premapped, frames, raw: None }),
        }]
    }

    #[test]
    fn a_node_process_running_its_source_needs_no_artifact_set() {
        let lib = ("/srv/api/node_modules/express/lib/router/index.js", Some(false));
        let internal = ("node:internal/process/task_queues", Some(false));
        // `tsx src/server.ts` (also from a directory named build), `node server.js`, `node --import tsx`.
        assert!(node_runs_from_source(Some("node"), &js(false, &[("/srv/api/src/routes/offer.ts", Some(true)), lib, internal])));
        assert!(node_runs_from_source(Some("node"), &js(false, &[("file:///home/ci/build/api/src/server.mts", Some(true))])));
        assert!(node_runs_from_source(Some("node"), &js(false, &[("/srv/api/server.js", Some(true)), lib])));
        // A library's own `dist` is not the app's build output; in_app absent falls back to the path.
        assert!(node_runs_from_source(Some("node"), &js(false, &[("/srv/api/src/a.js", None), ("/srv/api/node_modules/pg/dist/client.js", None)])));
        // Bundled or compiled: a Next server bundle, tsc output in dist, a webpack scheme, a minified file.
        assert!(!node_runs_from_source(Some("node"), &js(false, &[("/srv/web/.next/server/app/api/offer/route.js", Some(true))])));
        assert!(!node_runs_from_source(Some("node"), &js(false, &[("/srv/api/dist/server.js", Some(true)), lib])));
        assert!(!node_runs_from_source(Some("node"), &js(false, &[("C:\\srv\\api\\build\\index.cjs", Some(true))])));
        assert!(!node_runs_from_source(Some("node"), &js(false, &[("webpack-internal:///(rsc)/./src/app/page.js", Some(true))])));
        assert!(!node_runs_from_source(Some("node"), &js(false, &[("/srv/api/server.min.js", Some(true))])));
        // Only Node: a browser or app error without a set is still a gap; so is an empty answer.
        assert!(!node_runs_from_source(Some("web"), &js(false, &[("/src/app.ts", Some(true))])));
        assert!(!node_runs_from_source(Some("ios"), &js(false, &[("/src/app.ts", Some(true))])));
        assert!(!node_runs_from_source(Some("node"), &[]));
        // Premapped stacks never needed a set; the bundled one beside it decides.
        let mut both = js(true, &[("/srv/api/src/a.ts", Some(true))]);
        both.extend(js(false, &[("/srv/api/dist/a.js", Some(true))]));
        assert!(!node_runs_from_source(Some("node"), &both));
        // The Node fix for a bundled server names --enable-source-maps, not a mobile build step.
        assert!(fix_for("no_artifact_set_id", "sourcemap", Some("node")).contains("--enable-source-maps"));
    }
}
