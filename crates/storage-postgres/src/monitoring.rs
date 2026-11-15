//! Release monitoring proof (docs/adr/0038): canaries (a registered test error), their
//! recognition at ingest and grouping in the worker, and the stored per release × app state of
//! the monitoring check. The judgement itself is `argus_server::monitoring`; this is storage.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::errors::ErrorEventRow;
use crate::{Db, Result, Tx, jobs};

/// Job kind of one project's monitoring evaluation (Background lane).
pub const KIND_EVALUATE_MONITORING: &str = "evaluate_release_monitoring";
/// A canary relabels at most this many events: a token copied into real traffic stops hiding
/// errors after that, and every later one is an ordinary error.
pub const MAX_ARRIVALS: i32 = 10;
/// Live canaries a project may hold at once (each CI run registers one or a few).
pub const MAX_LIVE_CANARIES: i64 = 50;
/// A queued evaluation older than this is treated as lost and replaced.
const LOST_AFTER_SECS: f64 = 600.0;

/* ------------------------------------------------------------------------------- canaries */

pub struct NewCanary<'a> {
    pub token_sha256: &'a str,
    pub release: &'a str,
    pub platform: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub expires_at: DateTime<Utc>,
    pub created_by: &'a str,
}

/// Canaries of the project that have not expired yet.
pub async fn live_canaries(tx: &mut Tx, project_id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM canaries WHERE project_id = $1 AND expires_at > now()").bind(project_id).fetch_one(&mut **tx).await?)
}

pub async fn create_canary(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, c: &NewCanary<'_>) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO canaries (id, tenant_id, project_id, token_sha256, release, platform, environment, expires_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(c.token_sha256)
    .bind(c.release)
    .bind(c.platform)
    .bind(c.environment)
    .bind(c.expires_at)
    .bind(c.created_by)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// One candidate of a batch: an error event whose message carries a canary token.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub event_id: Uuid,
    pub token_sha256: String,
    pub release: Option<String>,
    pub platform: Option<String>,
    pub environment: Option<String>,
}

/// The candidates that are canaries: the token is registered for this project, unexpired, for
/// the event's release (and platform / environment when the canary names one), and the canary
/// has room for another arrival. Returns (event id, canary id).
pub async fn recognize(tx: &mut Tx, project_id: Uuid, candidates: &[Candidate]) -> Result<Vec<(Uuid, Uuid)>> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let col = |f: fn(&Candidate) -> Option<String>| candidates.iter().map(f).collect::<Vec<_>>();
    let rows = sqlx::query(
        "SELECT c.event_id, k.id
         FROM unnest($2::uuid[], $3::text[], $4::text[], $5::text[], $6::text[]) AS c(event_id, token, release, platform, environment)
         JOIN canaries k ON k.project_id = $1 AND k.token_sha256 = c.token AND k.expires_at > now() AND k.arrivals < $7
                        AND k.release = c.release
                        AND (k.platform IS NULL OR k.platform = c.platform)
                        AND (k.environment IS NULL OR k.environment = c.environment)",
    )
    .bind(project_id)
    .bind(candidates.iter().map(|c| c.event_id).collect::<Vec<_>>())
    .bind(col(|c| Some(c.token_sha256.clone())))
    .bind(col(|c| c.release.clone()))
    .bind(col(|c| c.platform.clone()))
    .bind(col(|c| c.environment.clone()))
    .bind(MAX_ARRIVALS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Records the arrivals of events that were stored now (`accepted`), in the ingest transaction:
/// the arrival rows, the canary's counter, and the event's mark the worker reads.
pub async fn record_arrivals(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, received_at: DateTime<Utc>, arrivals: &[(Uuid, Uuid)]) -> Result<u64> {
    if arrivals.is_empty() {
        return Ok(0);
    }
    let events: Vec<Uuid> = arrivals.iter().map(|a| a.0).collect();
    let canaries: Vec<Uuid> = arrivals.iter().map(|a| a.1).collect();
    let n = sqlx::query(
        "WITH a AS (
           INSERT INTO canary_arrivals (tenant_id, project_id, canary_id, event_id, received_at, platform, release, artifact_set_id)
           SELECT $1, $2, x.canary_id, x.event_id, $5, e.platform, e.release, e.artifact_set_id
           FROM unnest($3::uuid[], $4::uuid[]) AS x(event_id, canary_id)
           JOIN error_events e ON e.project_id = $2 AND e.event_id = x.event_id
           ON CONFLICT DO NOTHING
           RETURNING canary_id, event_id
         ), m AS (
           UPDATE error_events e SET canary_id = a.canary_id FROM a WHERE e.project_id = $2 AND e.event_id = a.event_id RETURNING 1
         )
         UPDATE canaries k SET arrivals = k.arrivals + c.n
         FROM (SELECT canary_id, count(*) AS n FROM a GROUP BY 1) c
         WHERE k.id = c.canary_id",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&events)
    .bind(&canaries)
    .bind(received_at)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

/// The canary an error event was recognised as, if any.
pub async fn canary_of(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT canary_id FROM error_events WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten())
}

/// The fingerprint of the canary issue of a platform.
pub fn canary_fingerprint(platform: Option<&str>) -> String {
    format!("argus-canary:{}", platform.unwrap_or("unknown"))
}

/// Groups a canary event into the project's canary issue of its platform, creating it on first
/// sight. Exactly one occurrence per event (keyed by event id); none of the release, priority,
/// flood or alert bookkeeping of `errors::assign_issue`. Returns the issue id.
pub async fn assign_canary_issue(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, ev: &ErrorEventRow, grouping_version: i32) -> Result<Uuid> {
    let hash = canary_fingerprint(ev.platform.as_deref());
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(format!("{project_id}:{hash}")).execute(&mut **tx).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT COALESCE(i.merged_into, i.id) FROM issue_fingerprints f JOIN issues i ON i.id = f.issue_id WHERE f.project_id = $1 AND f.fingerprint = $2",
    )
    .bind(project_id)
    .bind(&hash)
    .fetch_optional(&mut **tx)
    .await?;
    let issue_id = match existing {
        Some(id) => id,
        None => {
            let short_id: i64 = sqlx::query_scalar("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
                .bind(project_id)
                .fetch_one(&mut **tx)
                .await?;
            let id = Uuid::now_v7();
            let title = format!("Argus test error (canary) from {}", ev.platform.as_deref().unwrap_or("an app"));
            sqlx::query(
                "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, platform, provisional, grouping_version,
                                     first_seen_at, last_seen_at, first_occurred_at, last_occurred_at, first_release, last_release, canary, priority_dirty)
                 VALUES ($1, $2, $3, $4, $5, 'argus-build verify', 'ArgusCanary', 'info', $6, false, $7, $8, $8, $9, $9, $10, $10, true, false)",
            )
            .bind(id)
            .bind(tenant_id)
            .bind(project_id)
            .bind(short_id)
            .bind(title)
            .bind(&ev.platform)
            .bind(grouping_version)
            .bind(ev.received_at)
            .bind(ev.occurred_at)
            .bind(&ev.release)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "INSERT INTO issue_fingerprints (tenant_id, project_id, fingerprint, grouping_version, issue_id, provisional, components)
                 VALUES ($1, $2, $3, $4, $5, false, '{\"canary\": true}')",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(&hash)
            .bind(grouping_version)
            .bind(id)
            .execute(&mut **tx)
            .await?;
            id
        }
    };
    // No operation id: a canary is no step of a business flow.
    let inserted = sqlx::query(
        "INSERT INTO issue_occurrences (tenant_id, project_id, event_id, issue_id, occurred_at, received_at, release, environment, session_id, subject_id, platform)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(ev.event_id)
    .bind(issue_id)
    .bind(ev.occurred_at)
    .bind(ev.received_at)
    .bind(&ev.release)
    .bind(&ev.environment)
    .bind(ev.session_id)
    .bind(&ev.subject_id)
    .bind(&ev.platform)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 1 {
        sqlx::query(
            "UPDATE issues SET occurrence_count = occurrence_count + 1, last_seen_at = GREATEST(last_seen_at, $2),
                    last_occurred_at = GREATEST(last_occurred_at, $3), last_release = COALESCE($4, last_release)
             WHERE id = $1",
        )
        .bind(issue_id)
        .bind(ev.received_at)
        .bind(ev.occurred_at)
        .bind(&ev.release)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("UPDATE error_events SET issue_id = $3, fingerprint = $4, provisional = false, grouping_version = $5 WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(ev.event_id)
        .bind(issue_id)
        .bind(&hash)
        .bind(grouping_version)
        .execute(&mut **tx)
        .await?;
    Ok(issue_id)
}

/// The JSON of one arrival as the canary route and the monitoring check show it.
const ARRIVAL_JSON: &str = "jsonb_build_object(
    'event_id', a.event_id, 'issue_id', e.issue_id, 'canary_issue', COALESCE(i.canary, false), 'platform', a.platform, 'release', a.release,
    'environment', e.environment,
    'artifact_set_id', a.artifact_set_id, 'received_at', a.received_at, 'symbolication_status', e.symbolication_status,
    'grouped', e.issue_id IS NOT NULL,
    'top_frame', (SELECT jsonb_build_object('file', f -> 'file', 'line', f -> 'line', 'column', f -> 'column', 'function', f -> 'function', 'in_app', f -> 'in_app')
                  FROM jsonb_array_elements(COALESCE(e.derived #> '{exceptions,0,frames}', '[]'::jsonb)) WITH ORDINALITY AS fr(f, n)
                  ORDER BY (f ->> 'in_app')::boolean DESC NULLS LAST, n LIMIT 1),
    'grouping', CASE WHEN COALESCE(i.canary, false) THEN 'canary' WHEN e.issue_id IS NULL THEN 'pending' ELSE 'other' END)";

/// One canary with its arrivals (newest first, at most `MAX_ARRIVALS`).
pub async fn get_canary(tx: &mut Tx, project_id: Uuid, id: Uuid) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT jsonb_build_object('id', k.id, 'release', k.release, 'platform', k.platform, 'environment', k.environment,
                                   'created_at', k.created_at, 'expires_at', k.expires_at,
                                   'arrivals', COALESCE((SELECT jsonb_agg({ARRIVAL_JSON} ORDER BY a.received_at DESC)
                                                         FROM canary_arrivals a
                                                         LEFT JOIN error_events e ON e.project_id = a.project_id AND e.event_id = a.event_id
                                                         LEFT JOIN issues i ON i.id = e.issue_id
                                                         WHERE a.canary_id = k.id), '[]'::jsonb),
                                   'expired', k.expires_at <= now())
         FROM canaries k WHERE k.project_id = $1 AND k.id = $2"
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(id).fetch_optional(&mut **tx).await?)
}

/// The newest canary registered for a release × app (platform / environment: the canary's own,
/// or none), with its arrivals.
pub async fn latest_canary(tx: &mut Tx, project_id: Uuid, release: &str, platform: &str, environment: &str) -> Result<Option<Value>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM canaries WHERE project_id = $1 AND release = $2 AND (platform IS NULL OR platform = $3)
           AND (environment IS NULL OR $4 = '' OR environment = $4)
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(release)
    .bind(platform)
    .bind(environment)
    .fetch_optional(&mut **tx)
    .await?;
    match id {
        Some(id) => get_canary(tx, project_id, id).await,
        None => Ok(None),
    }
}

/* ----------------------------------------------------------------- the monitoring check */

/// One release × app: `''` stands for "not reported", like `release_scopes`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppKey {
    pub environment: String,
    pub platform: String,
    pub release: String,
}

/// A release × app the check looks at, and what showed it exists.
#[derive(Debug, Clone)]
pub struct LiveApp {
    pub key: AppKey,
    pub live_since: DateTime<Utc>,
    /// `events`, `canary`, `build`, `checked`.
    pub seen_by: Vec<String>,
    /// The release scope's traffic: sessions and non-error events.
    pub sessions: i64,
    pub traffic: i64,
}

/// The release × app combinations active since `since`: release scopes with events, canaries and
/// the environment their test error arrived from, uploaded builds, and the ones checked before.
///
/// What knows a release and platform but no environment (an uploaded build, a canary registered
/// without one, a stored check of such a placeholder that never counted an event) is *loose*
/// (docs/adr/0038 §3a): it joins the apps of its release and platform that have an environment
/// or events — their `seen_by` and `live_since` take it — and stands as its own environment-less
/// app only while there is none. A loose fact without a platform (the web probe registers its
/// canary so) joins every app of its release, or the environment-less placeholders of its
/// release when that is all there is. Newest first, at most `limit`.
pub async fn live_apps(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>, limit: usize) -> Result<Vec<LiveApp>> {
    let sql = format!(
        "SELECT environment, platform, release, first_seen_at AS at, 'events' AS source, sessions, events, true AS backed FROM release_scopes
           WHERE project_id = $1 AND last_seen_at >= $2
         UNION ALL
         SELECT COALESCE(environment, ''), COALESCE(platform, ''), release, created_at, 'canary', 0, 0, false FROM canaries
           WHERE project_id = $1 AND created_at >= $2
         UNION ALL
         -- A canary's arrival names the environment the app runs in (its event is no release
         -- traffic, so no scope shows it).
         SELECT COALESCE(e.environment, ''), COALESCE(a.platform, ''), a.release, a.received_at, 'canary', 0, 0, true
           FROM canary_arrivals a JOIN error_events e ON e.project_id = a.project_id AND e.event_id = a.event_id
           WHERE a.project_id = $1 AND a.received_at >= $2 AND a.release IS NOT NULL
         UNION ALL
         SELECT '', platform, release, created_at, 'build', 0, 0, false FROM artifact_sets
           WHERE project_id = $1 AND release IS NOT NULL AND created_at >= $2 AND status = 'ready' AND evicted_at IS NULL
         UNION ALL
         SELECT m.environment, m.platform, m.release, m.live_since, 'checked', 0, 0, ({}) FROM release_monitoring m
           WHERE m.project_id = $1 AND m.evaluated_at >= $2",
        counted("m")
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(since).fetch_all(&mut **tx).await?;
    let mut apps: BTreeMap<AppKey, LiveApp> = BTreeMap::new();
    let mut loose = Vec::new();
    for r in &rows {
        let key = AppKey { environment: r.get(0), platform: r.get(1), release: r.get(2) };
        let (at, source): (DateTime<Utc>, String) = (r.get(3), r.get(4));
        let (sessions, traffic): (i64, i64) = (r.get(5), r.get(6));
        if key.environment.is_empty() && !r.get::<bool, _>(7) {
            loose.push((key, at, source));
            continue;
        }
        let app = apps.entry(key.clone()).or_insert_with(|| LiveApp { key, live_since: at, seen_by: Vec::new(), sessions: 0, traffic: 0 });
        app.live_since = app.live_since.min(at);
        app.sessions += sessions;
        app.traffic += traffic;
        if !app.seen_by.contains(&source) {
            app.seen_by.push(source);
        }
    }
    // Facts with a platform first, so that one without finds the placeholders they made.
    loose.sort_by_key(|(k, _, _)| k.platform.is_empty());
    let backed: Vec<AppKey> = apps.keys().cloned().collect();
    for (key, at, source) in loose {
        let of_release = |k: &&AppKey| k.release == key.release && (key.platform.is_empty() || k.platform == key.platform);
        let mut targets: Vec<AppKey> = backed.iter().filter(of_release).cloned().collect();
        if targets.is_empty() && key.platform.is_empty() {
            targets = apps.keys().filter(of_release).cloned().collect();
        }
        if targets.is_empty() {
            targets.push(key.clone());
        }
        for t in targets {
            let app = apps.entry(t.clone()).or_insert_with(|| LiveApp { key: t, live_since: at, seen_by: Vec::new(), sessions: 0, traffic: 0 });
            app.live_since = app.live_since.min(at);
            if !app.seen_by.contains(&source) {
                app.seen_by.push(source.clone());
            }
        }
    }
    let mut out: Vec<LiveApp> = apps.into_values().collect();
    out.sort_by(|a, b| b.live_since.cmp(&a.live_since).then_with(|| a.key.cmp(&b.key)));
    out.truncate(limit);
    Ok(out)
}

/// SQL: the stored check `alias` counted at least one event.
fn counted(alias: &str) -> String {
    format!("EXISTS (SELECT 1 FROM jsonb_each_text({alias}.kind_counts) c WHERE c.value ~ '^[0-9]+$' AND c.value::bigint > 0)")
}

/// SQL: the stored check `m` is an environment-less placeholder that another stored app of its
/// release absorbs (docs/adr/0038 §3a) — the same rule as [`live_apps`]: it never counted an
/// event, and its release has an app of its platform with an environment or with events (a
/// placeholder without a platform: any other app of its release), checked within a day of it.
/// Such a row is not evaluated, listed or alarmed; the evaluation and the retention delete it.
fn absorbed(m: &str) -> String {
    format!(
        "({m}.environment = '' AND NOT {cm} AND EXISTS (
            SELECT 1 FROM release_monitoring n
            WHERE n.project_id = {m}.project_id AND n.release = {m}.release AND (n.environment, n.platform) <> ({m}.environment, {m}.platform)
              -- Live in the same look-back as the evaluation's (24 h), so that what it evaluated is
              -- never deleted behind it.
              AND n.evaluated_at >= {m}.evaluated_at - interval '24 hours'
              AND (({m}.platform = '' AND n.platform <> '')
                   OR (({m}.platform = '' OR n.platform = {m}.platform) AND (n.environment <> '' OR {cn})))))",
        cm = counted(m),
        cn = counted("n"),
    )
}

/// Deletes the project's absorbed placeholders (after an evaluation, which no longer checks them).
pub async fn drop_absorbed(tx: &mut Tx, project_id: Uuid) -> Result<u64> {
    let sql = format!("DELETE FROM release_monitoring m WHERE m.project_id = $1 AND {}", absorbed("m"));
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).execute(&mut **tx).await?.rows_affected())
}

/// Events of one release × app received in `[from, to)`, by kind.
pub async fn count_kinds(tx: &mut Tx, project_id: Uuid, key: &AppKey, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<BTreeMap<String, i64>> {
    let rows = sqlx::query(
        "SELECT kind, count(*) FROM events
         WHERE project_id = $1 AND received_at >= $2 AND received_at < $3 AND release = $4
           AND COALESCE(platform, '') = $5 AND COALESCE(environment, '') = $6
         GROUP BY kind",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&key.release)
    .bind(&key.platform)
    .bind(&key.environment)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// What the error events of one release × app in `[from, to)` say about its symbols: per named
/// artifact set and status, with what the server knows of that set (of this project only: the
/// join is on `project_id`, so a set of another project or tenant never counts); and the sets
/// uploaded for the release. A named set may have been uploaded for another release
/// (`set_release`): one build can serve several releases (docs/adr/0038 §10). Counts only, no event ids: the facts are stored with the check, and a stored
/// event id would outlive a deleted subject's events (`e2e security_deletion.rs`).
pub async fn symbol_facts(tx: &mut Tx, project_id: Uuid, key: &AppKey, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let named: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('artifact_set_id', e.artifact_set_id, 'status', e.symbolication_status, 'events', count(*),
                                   'canary_events', count(*) FILTER (WHERE e.canary_id IS NOT NULL),
                                   'set_known', bool_or(s.id IS NOT NULL), 'set_release', max(s.release), 'set_platform', max(s.platform),
                                   'set_status', max(s.status), 'set_evicted', bool_or(s.evicted_at IS NOT NULL),
                                   'set_uploaded_at', min(s.created_at))
         FROM error_events e LEFT JOIN artifact_sets s ON s.project_id = e.project_id AND s.artifact_set_id = e.artifact_set_id
         WHERE e.project_id = $1 AND e.received_at >= $2 AND e.received_at < $3 AND e.release = $4
           AND COALESCE(e.platform, '') = $5 AND COALESCE(e.environment, '') = $6
         GROUP BY e.artifact_set_id, e.symbolication_status
         ORDER BY max(e.received_at) DESC LIMIT 50",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&key.release)
    .bind(&key.platform)
    .bind(&key.environment)
    .fetch_all(&mut **tx)
    .await?;
    let uploaded: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('artifact_set_id', artifact_set_id, 'platform', platform, 'status', status, 'created_at', created_at,
                                   'evicted', evicted_at IS NOT NULL)
         FROM artifact_sets WHERE project_id = $1 AND release = $2 ORDER BY created_at DESC LIMIT 10",
    )
    .bind(project_id)
    .bind(&key.release)
    .fetch_all(&mut **tx)
    .await?;
    Ok(json!({ "named": named, "uploaded": uploaded }))
}

/// Whether a server runtime (node) of the project sent anything since `since`: a client's trace
/// link can only be expected where the project has both sides.
pub async fn has_server_side(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM release_scopes WHERE project_id = $1 AND platform = 'node' AND last_seen_at >= $2)")
        .bind(project_id)
        .bind(since)
        .fetch_one(&mut **tx)
        .await?)
}

/// What a check stored for one release × app.
#[derive(Debug, Clone)]
pub struct Stored {
    pub state: String,
    pub since: DateTime<Utc>,
    pub live_since: DateTime<Utc>,
    pub parts: Value,
    pub kind_counts: BTreeMap<String, i64>,
    pub counted_until: Option<DateTime<Utc>>,
    pub gate: Value,
    pub alerted_at: Option<DateTime<Utc>>,
}

fn counts_of(v: &Value) -> BTreeMap<String, i64> {
    v.as_object().map(|o| o.iter().filter_map(|(k, n)| n.as_i64().map(|n| (k.clone(), n))).collect()).unwrap_or_default()
}

pub async fn load(tx: &mut Tx, project_id: Uuid, key: &AppKey) -> Result<Option<Stored>> {
    let row = sqlx::query(
        "SELECT state, since, live_since, parts, kind_counts, counted_until, gate, alerted_at FROM release_monitoring
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4",
    )
    .bind(project_id)
    .bind(&key.environment)
    .bind(&key.platform)
    .bind(&key.release)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| Stored {
        state: r.get(0),
        since: r.get(1),
        live_since: r.get(2),
        parts: r.get(3),
        kind_counts: counts_of(&r.get::<Value, _>(4)),
        counted_until: r.get(5),
        gate: r.get(6),
        alerted_at: r.get(7),
    }))
}

/// The kind counts of the release of the same app checked before this one, if any.
pub async fn previous_profile(tx: &mut Tx, project_id: Uuid, key: &AppKey, live_since: DateTime<Utc>) -> Result<Option<(String, BTreeMap<String, i64>)>> {
    let row = sqlx::query(
        "SELECT release, kind_counts FROM release_monitoring
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release <> $4 AND live_since < $5
         ORDER BY live_since DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(&key.environment)
    .bind(&key.platform)
    .bind(&key.release)
    .bind(live_since)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| (r.get(0), counts_of(&r.get::<Value, _>(1)))))
}

/// What one evaluation decided for one release × app.
pub struct Evaluated<'a> {
    pub state: &'a str,
    pub since: DateTime<Utc>,
    pub live_since: DateTime<Utc>,
    pub summary: &'a str,
    pub parts: &'a Value,
    pub kind_counts: &'a BTreeMap<String, i64>,
    pub counted_until: DateTime<Utc>,
    pub gate: &'a Value,
    pub at: DateTime<Utc>,
}

pub async fn save(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, key: &AppKey, e: &Evaluated<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO release_monitoring (tenant_id, project_id, environment, platform, release, state, since, live_since, summary, parts,
                                         kind_counts, counted_until, gate, evaluated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
         ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
           state = EXCLUDED.state, since = EXCLUDED.since, live_since = LEAST(release_monitoring.live_since, EXCLUDED.live_since),
           summary = EXCLUDED.summary, parts = EXCLUDED.parts, kind_counts = EXCLUDED.kind_counts,
           counted_until = EXCLUDED.counted_until, gate = EXCLUDED.gate, evaluated_at = EXCLUDED.evaluated_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&key.environment)
    .bind(&key.platform)
    .bind(&key.release)
    .bind(e.state)
    .bind(e.since)
    .bind(e.live_since)
    .bind(e.summary)
    .bind(e.parts)
    .bind(serde_json::to_value(e.kind_counts)?)
    .bind(e.counted_until)
    .bind(e.gate)
    .bind(e.at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Marks the release × app as announced; false when it already was (another run got there).
pub async fn mark_alerted(tx: &mut Tx, project_id: Uuid, key: &AppKey) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE release_monitoring SET alerted_at = now()
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND alerted_at IS NULL",
    )
    .bind(project_id)
    .bind(&key.environment)
    .bind(&key.platform)
    .bind(&key.release)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// The stored check of a project: one release (optionally one platform), or every release × app
/// checked since `since`, newest first.
///
/// An absorbed placeholder (docs/adr/0038 §3a) is never listed, even before the evaluation that
/// deletes it has run (a row written by a server older than that rule).
pub async fn list(tx: &mut Tx, project_id: Uuid, release: Option<&str>, platform: Option<&str>, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT jsonb_build_object('release', m.release, 'platform', NULLIF(m.platform, ''), 'environment', NULLIF(m.environment, ''), 'state', m.state,
                                   'since', m.since, 'live_since', m.live_since, 'summary', m.summary, 'parts', m.parts, 'evaluated_at', m.evaluated_at,
                                   'alerted_at', m.alerted_at)
         FROM release_monitoring m
         WHERE m.project_id = $1 AND ($2::text IS NULL OR m.release = $2) AND ($3::text IS NULL OR m.platform = $3)
           AND ($2::text IS NOT NULL OR m.evaluated_at >= $4) AND NOT {}
         ORDER BY m.live_since DESC, m.release, m.platform, m.environment LIMIT $5",
        absorbed("m")
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(release).bind(platform).bind(since).bind(limit).fetch_all(&mut **tx).await?)
}

/* ------------------------------------------------------------------------------ retention */

/// What [`retention`] removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub canaries: u64,
    pub canary_arrivals: u64,
    pub checks: u64,
    pub runs: u64,
}

impl Removed {
    pub fn total(&self) -> u64 {
        self.canaries + self.canary_arrivals + self.checks + self.runs
    }
}

/// Retention of the release proof (docs/adr/0038 "Retention"), in the caller's tenant transaction:
///
/// * canaries that expired before `canaries_before` (the error retention: a canary's own error
///   event goes then too), with their arrivals;
/// * the stored check of a release × app not evaluated since `checks_before` (the timeline
///   retention: the events it was judged on are gone), except the newest release of each app
///   (environment × platform), which is the next release's baseline for the expected kinds; and
///   every absorbed environment-less placeholder (§3a), whatever its age (counted in `checks`);
/// * the evaluation queue row of a project with nothing queued that last ran before
///   `checks_before` (one row per project; `request` creates it again).
pub async fn retention(tx: &mut Tx, canaries_before: DateTime<Utc>, checks_before: DateTime<Utc>) -> Result<Removed> {
    let canary_arrivals = sqlx::query("DELETE FROM canary_arrivals a USING canaries k WHERE k.id = a.canary_id AND k.expires_at < $1")
        .bind(canaries_before)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let canaries = sqlx::query("DELETE FROM canaries WHERE expires_at < $1").bind(canaries_before).execute(&mut **tx).await?.rows_affected();
    // Absorbed placeholders (§3a) go whatever their age: the evaluation deletes them of a project it
    // checks, this of every other one (a row an older server wrote for a release now quiet).
    let placeholders =
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM release_monitoring m WHERE {}", absorbed("m")))).execute(&mut **tx).await?.rows_affected();
    let checks = placeholders
        + sqlx::query(
            "DELETE FROM release_monitoring m WHERE m.evaluated_at < $1
           AND EXISTS (SELECT 1 FROM release_monitoring n
                       WHERE n.project_id = m.project_id AND n.environment = m.environment AND n.platform = m.platform
                         AND (n.live_since, n.release) > (m.live_since, m.release))",
        )
        .bind(checks_before)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let runs = sqlx::query("DELETE FROM monitoring_runs WHERE queued_at IS NULL AND (ran_at IS NULL OR ran_at < $1)")
        .bind(checks_before)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(Removed { canaries, canary_arrivals, checks, runs })
}

/* ---------------------------------------------------------------------------- the queue */

/// Queues the project's evaluation in `delay_secs`, unless one is queued already (debounced like
/// the priority assessment: `queued_at` is cleared when the job starts).
pub async fn request(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, delay_secs: f64) -> Result<bool> {
    let queued: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar("SELECT queued_at FROM monitoring_runs WHERE project_id = $1").bind(project_id).fetch_optional(&mut **tx).await?;
    let now = Utc::now();
    if let Some(Some(at)) = queued
        && (now - at).num_milliseconds() as f64 / 1000.0 < LOST_AFTER_SECS + delay_secs.max(0.0)
    {
        return Ok(false);
    }
    if queued.is_none() {
        sqlx::query("INSERT INTO monitoring_runs (tenant_id, project_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(tenant_id)
            .bind(project_id)
            .execute(&mut **tx)
            .await?;
    }
    let n = sqlx::query(
        "UPDATE monitoring_runs SET queued_at = now()
         WHERE project_id = $1 AND (queued_at IS NULL OR queued_at < now() - make_interval(secs => $2))",
    )
    .bind(project_id)
    .bind(LOST_AFTER_SECS + delay_secs.max(0.0))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(false);
    }
    let run_at = now + chrono::Duration::milliseconds((delay_secs.max(0.0) * 1000.0) as i64);
    jobs::enqueue(tx, tenant_id, Some(project_id), KIND_EVALUATE_MONITORING, json!({}), Some(run_at)).await?;
    Ok(true)
}

/// The job started: what changes from now on queues the next one.
pub async fn begin(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid) -> Result<()> {
    sqlx::query("INSERT INTO monitoring_runs (tenant_id, project_id) VALUES ($1, $2) ON CONFLICT (project_id) DO UPDATE SET queued_at = NULL")
        .bind(tenant_id)
        .bind(project_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn finish(tx: &mut Tx, project_id: Uuid, counts: &Value) -> Result<()> {
    sqlx::query("UPDATE monitoring_runs SET ran_at = now(), last_run = $2 WHERE project_id = $1").bind(project_id).bind(counts).execute(&mut **tx).await?;
    Ok(())
}

impl Db {
    /// Queues the evaluation of every project with a release × app active in the last hour, or a
    /// live canary (the worker's recovery loop; each run is debounced by `request`).
    pub async fn ensure_monitoring_evaluations(&self, delay_secs: f64) -> Result<u64> {
        let mut queued = 0;
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let projects: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM projects p WHERE EXISTS (SELECT 1 FROM release_scopes s WHERE s.project_id = p.id AND s.last_seen_at >= now() - interval '1 hour')
                    OR EXISTS (SELECT 1 FROM canaries c WHERE c.project_id = p.id AND c.expires_at >= now() - interval '1 hour')
                    OR EXISTS (SELECT 1 FROM artifact_sets a WHERE a.project_id = p.id AND a.created_at >= now() - interval '1 hour')",
            )
            .fetch_all(&mut *tx)
            .await?;
            for project_id in projects {
                queued += u64::from(request(&mut tx, tenant_id, project_id, delay_secs).await?);
            }
            tx.commit().await?;
        }
        Ok(queued)
    }

    /// Release × apps whose check is `not_proven` while the release has traffic, of
    /// one tenant (one project when given), for `argus alarms`.
    pub async fn monitoring_alarms(&self, tenant_id: Uuid, project_id: Option<Uuid>, since: DateTime<Utc>) -> Result<Vec<Value>> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let sql = format!(
            "SELECT jsonb_build_object('project_id', p.id, 'project', p.slug, 'release', m.release, 'platform', NULLIF(m.platform, ''),
                                       'environment', NULLIF(m.environment, ''), 'state', m.state, 'since', m.since, 'live_since', m.live_since,
                                       'summary', m.summary, 'parts', m.parts)
             FROM release_monitoring m JOIN projects p ON p.id = m.project_id
             WHERE m.state = 'not_proven' AND m.evaluated_at >= $1 AND ($2::uuid IS NULL OR m.project_id = $2)
               -- The worker's alarm conditions held (it announced it), or it has been live for 30 minutes.
               AND (m.alerted_at IS NOT NULL OR m.live_since <= now() - interval '30 minutes')
               AND EXISTS (SELECT 1 FROM jsonb_array_elements(m.parts) x WHERE x ->> 'id' = 'events' AND x ->> 'status' = 'proven')
               AND NOT {}
             ORDER BY p.slug, m.live_since DESC LIMIT 100",
            absorbed("m")
        );
        let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(since).bind(project_id).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }
}
