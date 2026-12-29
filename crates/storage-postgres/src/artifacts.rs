//! Artifact sets, files, verified debug ids and exact-match lookups for the symbolication resolver.

use argus_domain::artifact::{ArtifactKind, Manifest};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

#[derive(Debug, Clone, Serialize)]
pub struct DebugIdView {
    pub debug_id: String,
    pub arch: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileView {
    #[serde(skip)]
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub bundle_name: Option<String>,
    pub sha256: String,
    pub size: i64,
    pub debug_id: Option<String>,
    pub state: String,
    pub detail: Option<String>,
    pub debug_ids: Vec<DebugIdView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetView {
    #[serde(skip)]
    pub id: Uuid,
    pub artifact_set_id: String,
    pub status: String,
    pub platform: String,
    pub release: Option<String>,
    pub dist: Option<String>,
    pub runtime_version: Option<String>,
    pub update_id: Option<String>,
    pub is_embedded: Option<bool>,
    pub git_sha: Option<String>,
    pub parent_artifact_set_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub ready_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub manifest_sha256: String,
    pub files: Vec<FileView>,
}

pub enum CreateOutcome {
    Created(SetView),
    /// Identical manifest was already registered (idempotent re-post).
    Existing(SetView),
    /// Same id, different manifest: sets are immutable.
    Conflict,
}

pub async fn get_set(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str) -> Result<Option<SetView>> {
    let Some(r) = sqlx::query(
        "SELECT id, artifact_set_id, status, platform, release, dist, runtime_version, update_id, is_embedded,
                git_sha, parent_artifact_set_id, created_at, ready_at, manifest_sha256
         FROM artifact_sets WHERE project_id = $1 AND artifact_set_id = $2",
    )
    .bind(project_id)
    .bind(artifact_set_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let id: Uuid = r.get("id");
    let files = sqlx::query(
        "SELECT a.id, a.name, a.kind, a.bundle_name, a.sha256, a.size, a.debug_id, a.state, a.detail,
                COALESCE((SELECT jsonb_agg(jsonb_build_object('debug_id', d.debug_id, 'arch', d.arch) ORDER BY d.debug_id)
                          FROM artifact_debug_ids d WHERE d.artifact_id = a.id), '[]'::jsonb) AS debug_ids
         FROM artifacts a WHERE a.set_id = $1 ORDER BY a.name",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let files = files
        .iter()
        .map(|f| {
            let ids: Value = f.get("debug_ids");
            FileView {
                id: f.get("id"),
                name: f.get("name"),
                kind: f.get("kind"),
                bundle_name: f.get("bundle_name"),
                sha256: f.get("sha256"),
                size: f.get("size"),
                debug_id: f.get("debug_id"),
                state: f.get("state"),
                detail: f.get("detail"),
                debug_ids: ids
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| DebugIdView {
                                debug_id: v["debug_id"].as_str().unwrap_or_default().to_string(),
                                arch: v["arch"].as_str().map(str::to_string),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect();
    Ok(Some(SetView {
        id,
        artifact_set_id: r.get("artifact_set_id"),
        status: r.get("status"),
        platform: r.get("platform"),
        release: r.get("release"),
        dist: r.get("dist"),
        runtime_version: r.get("runtime_version"),
        update_id: r.get("update_id"),
        is_embedded: r.get("is_embedded"),
        git_sha: r.get("git_sha"),
        parent_artifact_set_id: r.get("parent_artifact_set_id"),
        created_at: r.get("created_at"),
        ready_at: r.get("ready_at"),
        manifest_sha256: r.get("manifest_sha256"),
        files,
    }))
}

/// Registers a (normalized) manifest. Files whose blob the project already has are marked
/// `uploaded` right away only after re-validation by the caller, so this always starts `missing`.
pub async fn create_set(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, m: &Manifest) -> Result<CreateOutcome> {
    let digest = m.digest();
    let inserted = sqlx::query(
        "INSERT INTO artifact_sets (id, tenant_id, project_id, artifact_set_id, platform, release, dist, native_release,
           native_build, runtime_version, update_id, is_embedded, git_sha, parent_artifact_set_id, manifest_sha256)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (project_id, artifact_set_id) DO NOTHING RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(project_id)
    .bind(&m.artifact_set_id)
    .bind(&m.platform)
    .bind(&m.release)
    .bind(&m.dist)
    .bind(&m.native_release)
    .bind(&m.native_build)
    .bind(&m.runtime_version)
    .bind(&m.update_id)
    .bind(m.is_embedded)
    .bind(&m.git_sha)
    .bind(&m.parent_artifact_set_id)
    .bind(&digest)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(row) = inserted else {
        let existing = get_set(tx, project_id, &m.artifact_set_id).await?.ok_or("artifact set vanished")?;
        return Ok(if existing.manifest_sha256 == digest { CreateOutcome::Existing(existing) } else { CreateOutcome::Conflict });
    };
    let set_id: Uuid = row.get("id");
    for f in &m.files {
        sqlx::query(
            "INSERT INTO artifacts (id, tenant_id, project_id, set_id, kind, name, bundle_name, sha256, size, debug_id, meta)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(project_id)
        .bind(set_id)
        .bind(f.kind.as_str())
        .bind(&f.name)
        .bind(&f.bundle_name)
        .bind(&f.sha256)
        .bind(f.size as i64)
        .bind(&f.debug_id)
        .bind(serde_json::json!({ "declared_debug_ids": f.debug_ids }))
        .execute(&mut **tx)
        .await?;
    }
    reuse_verified_native(tx, tenant_id, project_id, set_id).await?;
    let view = get_set(tx, project_id, &m.artifact_set_id).await?.ok_or("artifact set vanished")?;
    Ok(CreateOutcome::Created(view))
}

/// Files whose exact bytes this project already stored and verified as the same kind are
/// `uploaded` at once, with the debug ids found in them then, so a build does not send e.g. an
/// unchanged 140 MB libreactnative.so again, and the blob store keeps one copy (content-addressed
/// per project: `blobs` has one row per sha256). Same sha256, same kind, same declared JS debug id
/// → same parser verdict. A file declaring a debug id the earlier verification did not find is
/// not reused (it is verified on its own upload). Never across projects (G7, security_isolation §0).
///
/// One index lookup per file of the new build (`artifacts_reuse`, migration 0037), never a pass
/// over the project's stored files: those grow with every build, and the client waits for this
/// answer. The index hands the copies out newest first, so the first one ends the lookup
/// (`artifact_quota.rs` counts the rows read).
///
/// `$1` project, `$2` the new set's row id, `$3` tenant.
pub const REUSE_VERIFIED_SQL: &str = "WITH pick AS (
           SELECT n.id, prev.id AS prev_id, prev.meta
             FROM artifacts n
             CROSS JOIN LATERAL (
               SELECT a.id, a.meta FROM artifacts a
                WHERE a.project_id = $1 AND a.sha256 = n.sha256 AND a.kind = n.kind AND a.state = 'uploaded'
                  AND a.debug_id IS NOT DISTINCT FROM n.debug_id AND a.set_id <> $2
                  AND EXISTS (SELECT 1 FROM blobs b WHERE b.project_id = $1 AND b.sha256 = n.sha256)
                ORDER BY a.uploaded_at DESC NULLS LAST
                LIMIT 1
             ) prev
            WHERE n.set_id = $2 AND n.state = 'missing'
         ), upd AS (
           UPDATE artifacts n
              SET state = 'uploaded', detail = NULL, uploaded_at = now(),
                  meta = n.meta || (pick.meta - 'declared_debug_ids') || jsonb_build_object('reused_from', pick.prev_id)
             FROM pick
            WHERE n.id = pick.id
              AND NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(COALESCE(n.meta -> 'declared_debug_ids', '[]'::jsonb)) x
                 WHERE NOT EXISTS (SELECT 1 FROM artifact_debug_ids d WHERE d.artifact_id = pick.prev_id AND d.debug_id = x ->> 'debug_id'))
           RETURNING n.id, pick.prev_id
         )
         INSERT INTO artifact_debug_ids (tenant_id, project_id, artifact_id, debug_id, arch)
         SELECT $3, $1, upd.id, d.debug_id, d.arch FROM upd JOIN artifact_debug_ids d ON d.artifact_id = upd.prev_id
         ON CONFLICT DO NOTHING";

async fn reuse_verified_native(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, set_id: Uuid) -> Result<()> {
    sqlx::query(REUSE_VERIFIED_SQL).bind(project_id).bind(set_id).bind(tenant_id).execute(&mut **tx).await?;
    Ok(())
}

pub struct VerifiedDebugId {
    pub debug_id: String,
    pub arch: Option<String>,
}

pub async fn mark_uploaded(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, artifact_id: Uuid, meta: Value, debug_ids: &[VerifiedDebugId]) -> Result<()> {
    sqlx::query("UPDATE artifacts SET state = 'uploaded', detail = NULL, uploaded_at = now(), meta = meta || $2 WHERE id = $1")
        .bind(artifact_id)
        .bind(meta)
        .execute(&mut **tx)
        .await?;
    for d in debug_ids {
        sqlx::query(
            "INSERT INTO artifact_debug_ids (tenant_id, project_id, artifact_id, debug_id, arch) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT DO NOTHING",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(artifact_id)
        .bind(&d.debug_id)
        .bind(&d.arch)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn mark_invalid(tx: &mut Tx, artifact_id: Uuid, detail: &str) -> Result<()> {
    sqlx::query("UPDATE artifacts SET state = 'invalid', detail = left($2, 1000) WHERE id = $1").bind(artifact_id).bind(detail).execute(&mut **tx).await?;
    Ok(())
}

pub async fn record_blob(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, sha256: &str, size: i64) -> Result<()> {
    sqlx::query("INSERT INTO blobs (tenant_id, project_id, sha256, size) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
        .bind(tenant_id)
        .bind(project_id)
        .bind(sha256)
        .bind(size)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Marks the set `ready` when every file is uploaded. Returns the wait keys (`set:…`, `debug:…`)
/// that unresolved events may be parked on, or `None` when the set is not complete.
pub async fn finalize_set(tx: &mut Tx, set: &SetView) -> Result<Option<Vec<String>>> {
    if set.files.iter().any(|f| f.state != "uploaded") {
        return Ok(None);
    }
    // A set the quota evicted and that was uploaded again is a stored build again.
    sqlx::query("UPDATE artifact_sets SET status = 'ready', ready_at = COALESCE(ready_at, now()), evicted_at = NULL, evicted_reason = NULL, evicted_bytes = NULL WHERE id = $1")
        .bind(set.id)
        .execute(&mut **tx)
        .await?;
    let mut keys = vec![format!("set:{}", set.artifact_set_id)];
    for f in &set.files {
        keys.extend(f.debug_ids.iter().map(|d| format!("debug:{}", d.debug_id)));
        if let Some(d) = &f.debug_id {
            keys.push(format!("debug:{d}"));
        }
    }
    keys.sort();
    keys.dedup();
    Ok(Some(keys))
}

// ---------------------------------------------------------------------------------------------
// Resolver lookups — exact identity only, never "closest release".
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FoundArtifact {
    pub artifact_id: Uuid,
    pub kind: ArtifactKind,
    pub name: String,
    pub sha256: String,
    pub artifact_set_id: String,
}

#[derive(Debug, Clone)]
pub enum Lookup {
    Found(FoundArtifact),
    /// No set / no file with that identity is known.
    Missing,
    /// The set exists but is not finalized yet (upload in progress).
    NotReady,
    /// The identity matched but the artifact failed validation.
    Invalid(String),
}

fn found(r: &sqlx::postgres::PgRow) -> Lookup {
    let state: String = r.get("state");
    let status: String = r.get("status");
    // The quota removed its bytes (docs/adr/0034 §3): "missing", the event waits on the set and a
    // re-upload wakes it; the evidence names the eviction (`eviction_of_set`).
    if state == "evicted" {
        return Lookup::Missing;
    }
    if state == "invalid" || status == "invalid" {
        return Lookup::Invalid(r.get::<Option<String>, _>("detail").unwrap_or_else(|| "artifact failed validation".into()));
    }
    if state != "uploaded" || status != "ready" {
        return Lookup::NotReady;
    }
    let kind: String = r.get("kind");
    match ArtifactKind::parse(&kind) {
        Some(kind) => Lookup::Found(FoundArtifact {
            artifact_id: r.get("id"),
            kind,
            name: r.get("name"),
            sha256: r.get("sha256"),
            artifact_set_id: r.get("artifact_set_id"),
        }),
        None => Lookup::Invalid(format!("unknown artifact kind {kind}")),
    }
}

const SELECT_ARTIFACT: &str = "SELECT a.id, a.kind, a.name, a.sha256, a.state, a.detail, s.status, s.artifact_set_id
     FROM artifacts a JOIN artifact_sets s ON s.id = a.set_id";

/// JS/Hermes source map for a generated file inside an exact artifact set.
/// `bundle_names` are the candidate spellings of the frame's file (full URL path, basename …).
pub async fn lookup_js_map(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str, bundle_names: &[String], debug_id: Option<&str>) -> Result<Lookup> {
    let set = sqlx::query("SELECT id, status FROM artifact_sets WHERE project_id = $1 AND artifact_set_id = $2")
        .bind(project_id)
        .bind(artifact_set_id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(set) = set else { return Ok(Lookup::Missing) };
    let set_id: Uuid = set.get("id");
    let sql = format!(
        "{SELECT_ARTIFACT} WHERE a.set_id = $1 AND a.kind IN ('sourcemap', 'hermes_sourcemap')
           AND (a.bundle_name = ANY($2) OR ($3::text IS NOT NULL AND a.debug_id = $3))
         ORDER BY (a.debug_id IS NOT DISTINCT FROM $3) DESC, array_position($2, a.bundle_name) LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(set_id).bind(bundle_names).bind(debug_id).fetch_optional(&mut **tx).await?;
    if let Some(r) = row {
        return Ok(found(&r));
    }
    // A set with exactly ONE source map describes exactly one bundle (a React Native build or an
    // OTA update). The runtime names that bundle by where it was stored on the device (an
    // expo-updates cache path, for instance), which no build step can know. The set id is the
    // identity here, so the single map is the right one. Sets with several maps (web chunks)
    // never take this path.
    let sql = format!("{SELECT_ARTIFACT} WHERE a.set_id = $1 AND a.kind IN ('sourcemap', 'hermes_sourcemap') ORDER BY a.name LIMIT 2");
    let maps = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(set_id).fetch_all(&mut **tx).await?;
    Ok(match maps.as_slice() {
        [only] => found(only),
        _ if set.get::<String, _>("status") != "ready" => Lookup::NotReady,
        _ => Lookup::Missing,
    })
}

/// The minified/bundled JS that a map belongs to (optional; improves function names).
pub async fn lookup_js_bundle(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str, bundle_name: &str) -> Result<Lookup> {
    let sql = format!("{SELECT_ARTIFACT} WHERE s.project_id = $1 AND s.artifact_set_id = $2 AND a.kind = 'js_bundle' AND a.name = $3 LIMIT 1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(artifact_set_id).bind(bundle_name).fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map_or(Lookup::Missing, found))
}

/// Native symbols by verified debug id (Mach-O UUID / ELF build id), anywhere in the project.
pub async fn lookup_debug_id(tx: &mut Tx, project_id: Uuid, debug_id: &str) -> Result<Lookup> {
    let sql = format!(
        "{SELECT_ARTIFACT} JOIN artifact_debug_ids d ON d.artifact_id = a.id
         WHERE d.project_id = $1 AND d.debug_id = $2
         ORDER BY (a.state = 'uploaded' AND s.status = 'ready') DESC, a.uploaded_at DESC NULLS LAST LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(debug_id).fetch_optional(&mut **tx).await?;
    if let Some(r) = row {
        return Ok(found(&r));
    }
    // Declared but not yet uploaded/verified: the manifest promised it, the blob is on its way.
    let declared = sqlx::query(
        "SELECT 1 AS x FROM artifacts a WHERE a.project_id = $1 AND a.state = 'missing'
           AND a.meta -> 'declared_debug_ids' @> jsonb_build_array(jsonb_build_object('debug_id', $2::text)) LIMIT 1",
    )
    .bind(project_id)
    .bind(debug_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(if declared.is_some() { Lookup::NotReady } else { Lookup::Missing })
}

/// A single-kind artifact (R8 mapping) in the set, falling back to parent sets (OTA → native build).
pub async fn lookup_kind_in_set(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str, kind: ArtifactKind) -> Result<Lookup> {
    let mut current = artifact_set_id.to_string();
    let mut first: Option<Lookup> = None;
    for _ in 0..4 {
        let set = sqlx::query("SELECT id, status, parent_artifact_set_id FROM artifact_sets WHERE project_id = $1 AND artifact_set_id = $2")
            .bind(project_id)
            .bind(&current)
            .fetch_optional(&mut **tx)
            .await?;
        let Some(set) = set else { break };
        let sql = format!("{SELECT_ARTIFACT} WHERE a.set_id = $1 AND a.kind = $2 ORDER BY a.name LIMIT 1");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(set.get::<Uuid, _>("id")).bind(kind.as_str()).fetch_optional(&mut **tx).await?;
        if let Some(r) = row {
            return Ok(found(&r));
        }
        if first.is_none() && set.get::<String, _>("status") != "ready" {
            first = Some(Lookup::NotReady);
        }
        match set.get::<Option<String>, _>("parent_artifact_set_id") {
            Some(parent) => current = parent,
            None => break,
        }
    }
    Ok(first.unwrap_or(Lookup::Missing))
}

/// Platform of an artifact set, when it exists. The resolver refuses a set of another platform:
/// an iOS event resolved through an Android build's map would get wrong source lines.
pub async fn set_platform(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str) -> Result<Option<String>> {
    Ok(sqlx::query("SELECT platform FROM artifact_sets WHERE project_id = $1 AND artifact_set_id = $2")
        .bind(project_id)
        .bind(artifact_set_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| r.get("platform")))
}

/// A native file as the diagnosis report shows it.
#[derive(Debug, Clone, Serialize)]
pub struct NativeFileView {
    pub artifact_set_id: String,
    pub set_status: String,
    pub name: String,
    pub kind: String,
    pub state: String,
    pub detail: Option<String>,
    pub debug_ids: Vec<String>,
    pub declared_debug_ids: Vec<String>,
    pub created_at: DateTime<Utc>,
}

fn native_view(r: &sqlx::postgres::PgRow) -> NativeFileView {
    let ids: Value = r.get("debug_ids");
    let declared: Value = r.get("declared");
    let strings = |v: &Value| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    NativeFileView {
        artifact_set_id: r.get("artifact_set_id"),
        set_status: r.get("status"),
        name: r.get("name"),
        kind: r.get("kind"),
        state: r.get("state"),
        detail: r.get("detail"),
        debug_ids: strings(&ids),
        declared_debug_ids: strings(&declared),
        created_at: r.get("created_at"),
    }
}

const NATIVE_VIEW: &str = "SELECT s.artifact_set_id, s.status, a.name, a.kind, a.state, a.detail, s.created_at,
            COALESCE((SELECT jsonb_agg(d.debug_id ORDER BY d.debug_id) FROM artifact_debug_ids d WHERE d.artifact_id = a.id), '[]'::jsonb) AS debug_ids,
            COALESCE((SELECT jsonb_agg(x ->> 'debug_id') FROM jsonb_array_elements(a.meta -> 'declared_debug_ids') x), '[]'::jsonb) AS declared
     FROM artifacts a JOIN artifact_sets s ON s.id = a.set_id";

/// Native files that carry or declare exactly this debug id (verified or still being uploaded).
pub async fn native_files_with_id(tx: &mut Tx, project_id: Uuid, debug_id: &str) -> Result<Vec<NativeFileView>> {
    let sql = format!(
        "{NATIVE_VIEW} WHERE a.project_id = $1 AND a.kind IN ('dsym', 'elf')
           AND (EXISTS (SELECT 1 FROM artifact_debug_ids d WHERE d.artifact_id = a.id AND d.debug_id = $2)
                OR a.meta -> 'declared_debug_ids' @> jsonb_build_array(jsonb_build_object('debug_id', $2::text)))
         ORDER BY s.created_at DESC LIMIT 5"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(debug_id).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(native_view).collect())
}

/// Native files for the same binary name (`…/App` of a dSYM, `<abi>/libfoo.so`): candidates that
/// were uploaded, but for another build. Newest first.
pub async fn native_files_named(tx: &mut Tx, project_id: Uuid, binary: &str) -> Result<Vec<NativeFileView>> {
    let sql = format!(
        "{NATIVE_VIEW} WHERE a.project_id = $1 AND a.kind IN ('dsym', 'elf') AND (a.name = $2 OR right(a.name, length($2) + 1) = '/' || $2)
         ORDER BY s.created_at DESC LIMIT 5"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(binary).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(native_view).collect())
}

/// The keys an unresolved event waits on (`set:<id>`, `debug:<id>`) and whether a (re)processing
/// job for it is queued or running.
pub async fn event_waits(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<(Vec<String>, bool)> {
    let keys = sqlx::query("SELECT wait_key FROM error_event_waits WHERE project_id = $1 AND event_id = $2 ORDER BY wait_key")
        .bind(project_id)
        .bind(event_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| r.get("wait_key"))
        .collect();
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE project_id = $1 AND kind = 'process_event' AND state IN ('queued', 'running')
                         AND payload ->> 'event_id' = $2::text)",
    )
    .bind(project_id)
    .bind(event_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    Ok((keys, queued))
}

/// All artifacts of a project that reference a blob (used for upload dedup + validation reuse).
pub async fn artifacts_in_set_by_sha(tx: &mut Tx, set_id: Uuid, sha256: &str) -> Result<Vec<FileView>> {
    let rows = sqlx::query(
        "SELECT id, name, kind, bundle_name, sha256, size, debug_id, state, detail, meta FROM artifacts WHERE set_id = $1 AND sha256 = $2 ORDER BY name",
    )
    .bind(set_id)
    .bind(sha256)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|f| {
            let meta: Value = f.get("meta");
            FileView {
                id: f.get("id"),
                name: f.get("name"),
                kind: f.get("kind"),
                bundle_name: f.get("bundle_name"),
                sha256: f.get("sha256"),
                size: f.get("size"),
                debug_id: f.get("debug_id"),
                state: f.get("state"),
                detail: f.get("detail"),
                // For not-yet-uploaded files this carries the *declared* ids to verify against.
                debug_ids: meta["declared_debug_ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| DebugIdView {
                                debug_id: v["debug_id"].as_str().unwrap_or_default().to_string(),
                                arch: v["arch"].as_str().map(str::to_string),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------
// Storage quota (G17, docs/adr/0034 §3, migration 0028).
// ---------------------------------------------------------------------------------------------

/// Seed of the per-project quota lock: uploads of one project decide room one at a time.
const QUOTA_LOCK_SEED: i64 = 0x5a17;

/// What the project's artifacts take in the blob store: each distinct file once.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct StorageUsage {
    pub used_bytes: i64,
    pub files: i64,
    /// Builds (artifact sets) that still hold at least one stored file.
    pub builds: i64,
    pub evicted_builds: i64,
    pub last_eviction_at: Option<DateTime<Utc>>,
    /// What the files would take if every build stored its own copy (the sum over builds).
    pub undeduplicated_bytes: i64,
}

pub async fn storage_usage(tx: &mut Tx, project_id: Uuid) -> Result<StorageUsage> {
    let r = sqlx::query(
        "SELECT COALESCE((SELECT sum(size) FROM blobs WHERE project_id = $1), 0)::bigint AS used,
                (SELECT count(*) FROM blobs WHERE project_id = $1) AS files,
                (SELECT count(*) FROM artifact_sets s WHERE s.project_id = $1
                   AND EXISTS (SELECT 1 FROM artifacts a WHERE a.set_id = s.id AND a.state = 'uploaded')) AS builds,
                (SELECT count(*) FROM artifact_sets WHERE project_id = $1 AND evicted_at IS NOT NULL) AS evicted,
                (SELECT max(evicted_at) FROM artifact_sets WHERE project_id = $1) AS last_eviction,
                COALESCE((SELECT sum(size) FROM artifacts WHERE project_id = $1 AND state = 'uploaded'), 0)::bigint AS undeduplicated",
    )
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(StorageUsage {
        used_bytes: r.get("used"),
        files: r.get("files"),
        builds: r.get("builds"),
        evicted_builds: r.get("evicted"),
        last_eviction_at: r.get("last_eviction"),
        undeduplicated_bytes: r.get("undeduplicated"),
    })
}

/// A build the quota evicted.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct EvictedBuild {
    pub artifact_set_id: String,
    pub platform: String,
    pub release: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Bytes its eviction freed: files no other stored build shares.
    pub freed_bytes: i64,
    /// It was in use in the protected window — its release had events, or an error of any release
    /// named it (`last_named_at`: one build serves several releases, ADR 0038 §10) —: evicted only
    /// because nothing older was left.
    pub release_active: bool,
}

/// What [`make_room`] decided.
#[derive(Debug, Clone, Serialize)]
pub struct Room {
    pub quota_bytes: i64,
    pub used_before: i64,
    /// Bytes this upload adds (0 when the project already stores the file).
    pub incoming_bytes: i64,
    pub used_after: i64,
    pub evicted: Vec<EvictedBuild>,
    /// Blob files whose rows were removed: delete them from the store after the commit.
    #[serde(skip)]
    pub freed_blobs: Vec<String>,
    pub fits: bool,
}

/// Makes room for a file of `size` bytes (`sha256`) uploaded into `keep_set`, under the project's
/// quota. Holds the project's quota lock to the end of the transaction, so concurrent uploads of
/// one project decide one after another. Evicts whole builds while the file does not fit:
///
/// 1. builds not in use, oldest first: their release had no event in the last
///    `protect_active_days` (or they name no release) and no error of any release named them in
///    that window;
/// 2. only then builds in use, oldest first. A build a newer release still runs (the same image
///    deployed for a later commit, a rollback, a promotion under another name) is in use although
///    the release it was uploaded for is long gone.
///
/// Never the build being uploaded, never a file another stored build still uses (its bytes stay
/// and count once), never the file being uploaded. `fits` is false when even evicting every other
/// build leaves no room: the caller refuses the upload and nothing is evicted (rolled back).
pub async fn make_room(tx: &mut Tx, project_id: Uuid, keep_set: Uuid, sha256: &str, size: i64, quota_bytes: i64, protect_active_days: i32) -> Result<Room> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(format!("artifact-quota:{project_id}"))
        .bind(QUOTA_LOCK_SEED)
        .execute(&mut **tx)
        .await?;
    let stored: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM blobs WHERE project_id = $1 AND sha256 = $2)")
        .bind(project_id)
        .bind(sha256)
        .fetch_one(&mut **tx)
        .await?;
    let incoming = if stored { 0 } else { size };
    let used_before: i64 =
        sqlx::query_scalar("SELECT COALESCE(sum(size), 0)::bigint FROM blobs WHERE project_id = $1").bind(project_id).fetch_one(&mut **tx).await?;
    let mut used = used_before;
    let mut evicted = Vec::new();
    let mut freed_blobs = Vec::new();
    while incoming > 0 && used + incoming > quota_bytes {
        let Some(c) = sqlx::query(
            "SELECT s.id, s.artifact_set_id, s.platform, s.release, s.created_at,
                    ((s.release IS NOT NULL AND EXISTS (SELECT 1 FROM releases r WHERE r.project_id = s.project_id AND r.release = s.release
                                                         AND r.last_seen_at >= now() - make_interval(days => $3)))
                     OR COALESCE(s.last_named_at >= now() - make_interval(days => $3), false)) AS active
             FROM artifact_sets s
             WHERE s.project_id = $1 AND s.id <> $2 AND EXISTS (SELECT 1 FROM artifacts a WHERE a.set_id = s.id AND a.state = 'uploaded')
             ORDER BY active, s.created_at, s.id
             LIMIT 1",
        )
        .bind(project_id)
        .bind(keep_set)
        .bind(protect_active_days)
        .fetch_optional(&mut **tx)
        .await?
        else {
            break;
        };
        let set_id: Uuid = c.get("id");
        let shas: Vec<String> = sqlx::query_scalar(
            "UPDATE artifacts SET state = 'evicted', detail = 'evicted by the project''s artifact storage quota' WHERE set_id = $1 AND state = 'uploaded' RETURNING sha256",
        )
        .bind(set_id)
        .fetch_all(&mut **tx)
        .await?;
        let freed = sqlx::query(
            "DELETE FROM blobs b WHERE b.project_id = $1 AND b.sha256 = ANY($2) AND b.sha256 <> $3
               AND NOT EXISTS (SELECT 1 FROM artifacts a WHERE a.project_id = $1 AND a.sha256 = b.sha256 AND a.state = 'uploaded')
             RETURNING b.sha256, b.size",
        )
        .bind(project_id)
        .bind(&shas)
        .bind(sha256)
        .fetch_all(&mut **tx)
        .await?;
        let freed_bytes: i64 = freed.iter().map(|r| r.get::<i64, _>("size")).sum();
        freed_blobs.extend(freed.iter().map(|r| r.get::<String, _>("sha256")));
        sqlx::query("UPDATE artifact_sets SET evicted_at = now(), evicted_reason = 'quota', evicted_bytes = $2 WHERE id = $1")
            .bind(set_id)
            .bind(freed_bytes)
            .execute(&mut **tx)
            .await?;
        used -= freed_bytes;
        evicted.push(EvictedBuild {
            artifact_set_id: c.get("artifact_set_id"),
            platform: c.get("platform"),
            release: c.get("release"),
            created_at: c.get("created_at"),
            freed_bytes,
            release_active: c.get("active"),
        });
    }
    let fits = used + incoming <= quota_bytes;
    Ok(Room { quota_bytes, used_before, incoming_bytes: incoming, used_after: used + incoming, evicted, freed_blobs, fits })
}

/// An error event named this set at `at`: the build is in use (by whichever release), so the
/// quota keeps it with the builds of active releases (`make_room`). Written at most about once an
/// hour per set: a plain `UPDATE` locks only the row it changes, so the busy path takes no lock in
/// between. A set the project does not have (or of another project) is not touched.
pub async fn note_named(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str, at: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "UPDATE artifact_sets SET last_named_at = $3
         WHERE project_id = $1 AND artifact_set_id = $2 AND (last_named_at IS NULL OR last_named_at < $3 - interval '1 hour')",
    )
    .bind(project_id)
    .bind(artifact_set_id)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// When and why the quota evicted a set (`None`: it was not evicted, or it was uploaded again).
pub async fn eviction_of_set(tx: &mut Tx, project_id: Uuid, artifact_set_id: &str) -> Result<Option<(DateTime<Utc>, String)>> {
    Ok(sqlx::query("SELECT evicted_at, evicted_reason FROM artifact_sets WHERE project_id = $1 AND artifact_set_id = $2 AND evicted_at IS NOT NULL")
        .bind(project_id)
        .bind(artifact_set_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| (r.get("evicted_at"), r.get::<Option<String>, _>("evicted_reason").unwrap_or_else(|| "quota".into()))))
}

/// Builds the quota evicted most recently (newest first), for the artifact health view.
pub async fn recent_evictions(tx: &mut Tx, project_id: Uuid, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT jsonb_build_object('artifact_set_id', artifact_set_id, 'platform', platform, 'release', release, 'created_at', created_at,
                                   'evicted_at', evicted_at, 'reason', evicted_reason, 'freed_bytes', evicted_bytes)
         FROM artifact_sets WHERE project_id = $1 AND evicted_at IS NOT NULL ORDER BY evicted_at DESC, created_at DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}
