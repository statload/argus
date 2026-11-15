//! Reads and writes behind the integration diagnosis (docs/adr/0022): the rollup of what ingest
//! turned away per project (`ingest_rejections`), the status of a credential ingest refused, and
//! the bounded fact queries `GET …/diagnose` is built from. Every query is scoped to one project
//! and to a `received_at` window (the server's clock), so a skewed client clock cannot hide
//! anything from it.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::{Result, Tx};

/// One counter delta to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectionDelta {
    pub project_id: Uuid,
    pub bucket: DateTime<Utc>,
    pub class: &'static str,
    pub reason: String,
    pub count: i64,
    pub last_at: DateTime<Utc>,
    pub last_detail: Option<String>,
    pub last_event_id: Option<Uuid>,
}

/// Adds the deltas of one tenant in one statement; the newest example wins. `deltas` must not
/// repeat a (project, bucket, class, reason) key. A deleted project is skipped (join).
pub async fn add_rejections(tx: &mut Tx, deltas: &[RejectionDelta]) -> Result<()> {
    if deltas.is_empty() {
        return Ok(());
    }
    let col = |f: fn(&RejectionDelta) -> Value| Value::Array(deltas.iter().map(f).collect());
    let rows = col(|d| {
        serde_json::json!({
            "project_id": d.project_id, "bucket": d.bucket, "class": d.class, "reason": d.reason, "count": d.count,
            "last_at": d.last_at, "last_detail": d.last_detail, "last_event_id": d.last_event_id,
        })
    });
    sqlx::query(
        r#"
        INSERT INTO ingest_rejections (tenant_id, project_id, bucket, class, reason, count, last_at, last_detail, last_event_id)
        SELECT p.tenant_id, u.project_id, u.bucket, u.class, u.reason, u.count, u.last_at, left(u.last_detail, 300), u.last_event_id
        FROM jsonb_to_recordset($1::jsonb) AS u(project_id uuid, bucket timestamptz, class text, reason text, count bigint,
                                                 last_at timestamptz, last_detail text, last_event_id uuid)
        JOIN projects p ON p.id = u.project_id
        ON CONFLICT (project_id, bucket, class, reason) DO UPDATE SET
          count = ingest_rejections.count + EXCLUDED.count,
          last_at = GREATEST(ingest_rejections.last_at, EXCLUDED.last_at),
          last_detail = CASE WHEN EXCLUDED.last_at >= ingest_rejections.last_at THEN EXCLUDED.last_detail ELSE ingest_rejections.last_detail END,
          last_event_id = CASE WHEN EXCLUDED.last_at >= ingest_rejections.last_at THEN EXCLUDED.last_event_id ELSE ingest_rejections.last_event_id END
        "#,
    )
    .bind(rows)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Rejections of one project in `[from, to)`, one entry per (class, reason): total count, the
/// newest time, detail and event id.
pub async fn rejection_summary(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('class', class, 'reason', reason, 'count', sum(count),
                 'last_at', max(last_at),
                 'last_detail', (array_agg(last_detail ORDER BY last_at DESC))[1],
                 'last_event_id', (array_agg(last_event_id ORDER BY last_at DESC))[1]) AS v
        FROM ingest_rejections WHERE project_id = $1 AND bucket >= $2 AND bucket < $3
        GROUP BY class, reason ORDER BY sum(count) DESC, class, reason
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get("v")).collect())
}

/// Retention (called from tenant retention, with the drop rollup's cutoff).
pub async fn delete_rejections_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM ingest_rejections WHERE bucket < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected())
}

/// What a credential that ingest refused is, when it exists at all: its project, kind and
/// whether it was revoked. `None` for a token that was never issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStatus {
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: String,
    pub revoked_at: Option<DateTime<Utc>>,
    /// Set for a key issued with an expiry or rotated (docs/adr/0021).
    pub expires_at: Option<DateTime<Utc>>,
}

pub async fn key_status(pool: &PgPool, token: &str) -> Result<Option<KeyStatus>> {
    let row = sqlx::query("SELECT tenant_id, project_id, kind, revoked_at, expires_at FROM argus_api_key_status($1)")
        .bind(crate::auth::hash_token(token))
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| KeyStatus {
        tenant_id: r.get("tenant_id"),
        project_id: r.get("project_id"),
        kind: r.get("kind"),
        revoked_at: r.get("revoked_at"),
        expires_at: r.get("expires_at"),
    }))
}

/// Narrowing of the arrival questions; every field is optional.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub release: Option<String>,
    pub platform: Option<String>,
    pub environment: Option<String>,
    pub session_id: Option<Uuid>,
}

/// What arrived in `[from, to)` (server receive time): counts per kind, the platforms, releases,
/// environments and SDKs seen, the newest receive time, and the clock offset of the newest
/// runtimes (occurred − received of each runtime's least-delayed event: queueing on the device
/// only ever makes a clock look behind). Bounded: at most the newest 5 000 events are examined
/// for the offsets and the SDK names.
pub async fn arrival(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, s: &Scope) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH e AS (
          SELECT kind, name, platform, release, environment, received_at, occurred_at, runtime_id, payload
          FROM events
          WHERE project_id = $1 AND received_at >= $2 AND received_at < $3
            AND ($4::text IS NULL OR release = $4) AND ($5::text IS NULL OR platform = $5)
            AND ($6::text IS NULL OR environment = $6) AND ($7::uuid IS NULL OR session_id = $7)
        ), newest AS (SELECT * FROM e ORDER BY received_at DESC LIMIT 5000),
        skew AS (
          -- occurred − received = clock offset − time the event waited on the device. The wait is
          -- never negative, so the runtime's least-delayed event is the estimate: a median would
          -- read a phone's queued deliveries as a clock behind (docs/adr/0029).
          SELECT runtime_id, platform, release,
                 max(extract(epoch FROM occurred_at - received_at)) AS offset_s,
                 count(*) AS n, max(received_at) AS last
          FROM newest WHERE runtime_id IS NOT NULL
            -- recovered crash reports and late offline uploads are old on purpose
            AND kind NOT IN ('crash')
          GROUP BY runtime_id, platform, release
        )
        SELECT jsonb_build_object(
          'total', (SELECT count(*) FROM e),
          'by_kind', COALESCE((SELECT jsonb_object_agg(kind, n) FROM (SELECT kind, count(*) AS n FROM e GROUP BY kind) k), '{}'::jsonb),
          'platforms', COALESCE((SELECT jsonb_agg(DISTINCT platform) FROM e WHERE platform IS NOT NULL), '[]'::jsonb),
          'releases', COALESCE((SELECT jsonb_agg(r ORDER BY last DESC) FROM (SELECT release AS r, max(received_at) AS last FROM e WHERE release IS NOT NULL GROUP BY 1 ORDER BY 2 DESC LIMIT 10) x), '[]'::jsonb),
          'environments', COALESCE((SELECT jsonb_agg(DISTINCT environment) FROM e WHERE environment IS NOT NULL), '[]'::jsonb),
          'without_release', (SELECT count(*) FROM e WHERE release IS NULL AND kind IN ('error', 'crash')),
          'last_received_at', (SELECT max(received_at) FROM e),
          'last_error_received_at', (SELECT max(received_at) FROM e WHERE kind IN ('error', 'crash')),
          'runtimes', (SELECT count(DISTINCT runtime_id) FROM newest),
          'clock_offsets', COALESCE((SELECT jsonb_agg(jsonb_build_object('runtime_id', runtime_id, 'platform', platform, 'release', release,
                                                       'offset_seconds', round(offset_s::numeric, 1), 'events', n) ORDER BY abs(offset_s) DESC)
                                     FROM (SELECT * FROM skew ORDER BY abs(offset_s) DESC LIMIT 10) s), '[]'::jsonb)
        ) AS v
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&s.release)
    .bind(&s.platform)
    .bind(&s.environment)
    .bind(s.session_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("v"))
}

/// The newest `sdk.health` report of each runtime in the window (at most 50 runtimes), with the
/// platform and release it was sent under.
pub async fn health_reports(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, s: &Scope) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('runtime_id', runtime_id, 'platform', platform, 'release', release, 'environment', environment,
                                  'occurred_at', occurred_at, 'received_at', received_at,
                                  'attributes', payload -> 'attributes') AS v
        FROM (
          SELECT DISTINCT ON (runtime_id) runtime_id, platform, release, environment, occurred_at, received_at, payload
          FROM events
          WHERE project_id = $1 AND kind = 'health' AND name = 'sdk.health' AND received_at >= $2 AND received_at < $3
            AND ($4::text IS NULL OR release = $4) AND ($5::text IS NULL OR platform = $5)
            AND ($6::text IS NULL OR environment = $6) AND ($7::uuid IS NULL OR session_id = $7)
          ORDER BY runtime_id, received_at DESC
        ) h
        ORDER BY received_at DESC LIMIT 50
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&s.release)
    .bind(&s.platform)
    .bind(&s.environment)
    .bind(s.session_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get("v")).collect())
}

/// Error / crash events of the window by symbolication status, and the artifact identities the
/// unresolved ones named (at most 20, newest first).
pub async fn symbolication(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, s: &Scope) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH e AS (
          SELECT symbolication_status, artifact_set_id, platform, release, received_at, event_id
          FROM error_events
          WHERE project_id = $1 AND received_at >= $2 AND received_at < $3
            AND ($4::text IS NULL OR release = $4) AND ($5::text IS NULL OR platform = $5)
            AND ($6::text IS NULL OR environment = $6) AND ($7::uuid IS NULL OR session_id = $7)
        )
        SELECT jsonb_build_object(
          'by_status', COALESCE((SELECT jsonb_object_agg(symbolication_status, n) FROM (SELECT symbolication_status, count(*) AS n FROM e GROUP BY 1) s), '{}'::jsonb),
          'unresolved', COALESCE((SELECT jsonb_agg(x ORDER BY last DESC) FROM (
              SELECT jsonb_build_object('artifact_set_id', artifact_set_id, 'platform', platform, 'release', release, 'status', symbolication_status,
                                        'events', count(*), 'example_event_id', (array_agg(event_id ORDER BY received_at DESC))[1]) AS x,
                     max(received_at) AS last
              FROM e WHERE symbolication_status IN ('missing_artifact', 'invalid_artifact', 'partial', 'failed')
              GROUP BY artifact_set_id, platform, release, symbolication_status ORDER BY max(received_at) DESC LIMIT 20) u), '[]'::jsonb)
        ) AS v
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&s.release)
    .bind(&s.platform)
    .bind(&s.environment)
    .bind(s.session_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("v"))
}

/// Client errors of the window (a browser: `web`; a mobile app: `ios` / `android`) that carry a
/// trace id, and how many of those traces also hold an event of a server runtime (node). At most
/// the newest 200 such errors are examined. `web_errors` keeps counting browser errors only
/// (schema v1); `client_errors` and `client_platforms` cover every client platform.
///
/// `by_platform` splits the evidence per client platform and says whether its requests sent
/// `traceparent` at all: `requests_propagated` / `requests_not_propagated` count its traced
/// requests by `attributes.trace_propagated`, and `unpropagated_errors` are traced errors made
/// from a request whose ids never left the device (no backend could continue that trace), which
/// `examined` / `joined_server` there leave out (docs/adr/0038 §3, "trace_link").
pub async fn trace_links(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, s: &Scope) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH web AS (
          SELECT event_id, trace_id, received_at, platform FROM error_events
          WHERE project_id = $1 AND received_at >= $2 AND received_at < $3 AND platform IN ('web', 'ios', 'android')
            AND ($4::text IS NULL OR release = $4) AND ($5::text IS NULL OR environment = $5) AND ($6::uuid IS NULL OR session_id = $6)
        ), traced AS (SELECT * FROM web WHERE trace_id IS NOT NULL ORDER BY received_at DESC LIMIT 200),
        joined AS (
          SELECT t.event_id, t.trace_id, t.platform,
                 EXISTS (SELECT 1 FROM events x WHERE x.project_id = $1 AND x.trace_id = t.trace_id AND x.platform = 'node'
                         AND x.received_at >= $2 - interval '1 hour' AND x.received_at < $3 + interval '1 hour') AS has_server,
                 EXISTS (SELECT 1 FROM events x WHERE x.project_id = $1 AND x.trace_id = t.trace_id AND x.platform IN ('web', 'ios', 'android') AND x.kind = 'network'
                         AND x.received_at >= $2 - interval '1 hour' AND x.received_at < $3 + interval '1 hour') AS has_client_request,
                 EXISTS (SELECT 1 FROM events x WHERE x.project_id = $1 AND x.trace_id = t.trace_id AND x.platform = t.platform AND x.kind = 'network'
                         AND x.payload #>> '{attributes,trace_propagated}' = 'false'
                         AND x.received_at >= $2 - interval '1 hour' AND x.received_at < $3 + interval '1 hour') AS unpropagated
          FROM traced t
        ), net AS (
          SELECT x.platform,
                 count(*) FILTER (WHERE x.payload #>> '{attributes,trace_propagated}' IS DISTINCT FROM 'false') AS propagated,
                 count(*) FILTER (WHERE x.payload #>> '{attributes,trace_propagated}' = 'false') AS not_propagated
          FROM events x
          WHERE x.project_id = $1 AND x.platform IN ('web', 'ios', 'android') AND x.kind = 'network' AND x.trace_id IS NOT NULL
            AND x.received_at >= $2 AND x.received_at < $3
            AND ($4::text IS NULL OR x.release = $4) AND ($5::text IS NULL OR x.environment = $5) AND ($6::uuid IS NULL OR x.session_id = $6)
          GROUP BY x.platform
        ), plats AS (SELECT platform FROM web UNION SELECT platform FROM net)
        SELECT jsonb_build_object(
          'by_platform', COALESCE((SELECT jsonb_object_agg(p.platform, jsonb_build_object(
              'errors', (SELECT count(*) FROM web w WHERE w.platform = p.platform),
              'examined', (SELECT count(*) FROM joined j WHERE j.platform = p.platform AND NOT j.unpropagated),
              'joined_server', (SELECT count(*) FROM joined j WHERE j.platform = p.platform AND NOT j.unpropagated AND j.has_server),
              'unpropagated_errors', (SELECT count(*) FROM joined j WHERE j.platform = p.platform AND j.unpropagated),
              'requests_propagated', COALESCE((SELECT n.propagated FROM net n WHERE n.platform = p.platform), 0),
              'requests_not_propagated', COALESCE((SELECT n.not_propagated FROM net n WHERE n.platform = p.platform), 0)))
            FROM plats p), '{}'::jsonb),
          'web_errors', (SELECT count(*) FROM web WHERE platform = 'web'),
          'client_errors', (SELECT count(*) FROM web),
          'client_platforms', COALESCE((SELECT jsonb_agg(DISTINCT platform) FROM web), '[]'::jsonb),
          'web_errors_with_trace', (SELECT count(*) FROM web WHERE trace_id IS NOT NULL),
          'examined', (SELECT count(*) FROM joined),
          'joined_server', (SELECT count(*) FROM joined WHERE has_server),
          'with_client_request', (SELECT count(*) FROM joined WHERE has_client_request),
          'server_events_in_window', (SELECT count(*) FROM events x WHERE x.project_id = $1 AND x.platform = 'node' AND x.received_at >= $2 AND x.received_at < $3),
          -- A server-kind span with a parent continued a trace it received (traceparent); nested
          -- spans (a procedure inside the request) have parents of their own and do not count.
          'server_requests_with_inbound_trace', (SELECT count(*) FROM events x WHERE x.project_id = $1 AND x.platform = 'node' AND x.kind = 'span'
                                                   AND x.payload #>> '{span,kind}' = 'server'
                                                   AND x.parent_span_id IS NOT NULL AND x.received_at >= $2 AND x.received_at < $3),
          'example_unjoined', (SELECT jsonb_build_object('event_id', event_id, 'trace_id', trace_id) FROM joined WHERE NOT has_server LIMIT 1),
          -- Failed client requests (5xx / error outcome) that sent `traceparent` (a browser: same-origin
          -- or a propagation target; an app: a propagation target only): the server's handling of them
          -- must be in the same trace. Successful ones are left out: a static file or a prefetch has
          -- no server span to join.
          'requests', (
            WITH r AS (
              SELECT x.trace_id, x.platform FROM events x
              WHERE x.project_id = $1 AND x.platform IN ('web', 'ios', 'android') AND x.kind = 'network' AND x.trace_id IS NOT NULL
                AND x.received_at >= $2 AND x.received_at < $3
                AND x.payload #>> '{attributes,trace_propagated}' IS DISTINCT FROM 'false'
                AND (x.outcome = 'error' OR (x.payload #>> '{attributes,status_code}') ~ '^5[0-9][0-9]$')
                AND ($4::text IS NULL OR x.release = $4) AND ($5::text IS NULL OR x.environment = $5) AND ($6::uuid IS NULL OR x.session_id = $6)
              ORDER BY x.received_at DESC LIMIT 200
            ), rj AS (
              SELECT r.trace_id, r.platform, EXISTS (SELECT 1 FROM events s WHERE s.project_id = $1 AND s.trace_id = r.trace_id AND s.platform = 'node'
                                         AND s.received_at >= $2 - interval '1 hour' AND s.received_at < $3 + interval '1 hour') AS has_server
              FROM r
            )
            SELECT jsonb_build_object('examined', count(*), 'joined_server', count(*) FILTER (WHERE has_server),
                                      'platforms', COALESCE(jsonb_agg(DISTINCT platform), '[]'::jsonb),
                                      'example_unjoined', (array_agg(trace_id) FILTER (WHERE NOT has_server))[1],
                                      'by_platform', COALESCE((SELECT jsonb_object_agg(q.platform, jsonb_build_object('examined', q.n, 'joined_server', q.j))
                                                               FROM (SELECT platform, count(*) AS n, count(*) FILTER (WHERE has_server) AS j FROM rj GROUP BY platform) q), '{}'::jsonb))
            FROM rj)
        ) AS v
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(&s.release)
    .bind(&s.environment)
    .bind(s.session_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("v"))
}

/// One event wherever it is: the timeline table, the error table (with its issue), and the dedup
/// ledger (it arrived, even if the timeline row aged out). `None` when no table knows it.
pub async fn locate_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'event_id', $2::uuid,
          'first_received_at', d.first_received_at,
          'timeline', (SELECT jsonb_build_object('kind', e.kind, 'name', e.name, 'level', e.level, 'platform', e.platform, 'release', e.release,
                                                 'environment', e.environment, 'received_at', e.received_at, 'occurred_at', e.occurred_at,
                                                 'session_id', e.session_id, 'trace_id', e.trace_id, 'runtime_id', e.runtime_id)
                       FROM events e WHERE e.project_id = $1 AND e.event_id = $2 AND e.received_at = d.first_received_at LIMIT 1),
          'error', (SELECT jsonb_build_object('kind', x.kind, 'platform', x.platform, 'release', x.release, 'environment', x.environment,
                                              'received_at', x.received_at, 'occurred_at', x.occurred_at, 'processed_at', x.processed_at,
                                              'symbolication_status', x.symbolication_status, 'artifact_set_id', x.artifact_set_id,
                                              'level', x.payload ->> 'level', 'trace_id', x.trace_id, 'issue_id', x.issue_id)
                    FROM error_events x WHERE x.project_id = $1 AND x.event_id = $2),
          'issue', (SELECT jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'state', i.state, 'level', i.level,
                                              'resolved_at', i.resolved_at, 'resolved_in_release', i.resolved_in_release,
                                              'merged_into', i.merged_into, 'occurrence_count', i.occurrence_count,
                                              'last_seen_at', i.last_seen_at, 'last_occurred_at', i.last_occurred_at)
                    FROM error_events x JOIN issues i ON i.id = x.issue_id WHERE x.project_id = $1 AND x.event_id = $2)
        ) AS v
        FROM (SELECT $2::uuid AS id) q
        LEFT JOIN event_dedup d ON d.project_id = $1 AND d.event_id = $2
        "#,
    )
    .bind(project_id)
    .bind(event_id)
    .fetch_one(&mut **tx)
    .await?;
    let v: Value = row.get("v");
    let known = !v["first_received_at"].is_null() || !v["error"].is_null() || !v["timeline"].is_null();
    Ok(known.then_some(v))
}

/// The processing job of one event, if it is still in the queue (a finished job is deleted).
pub async fn event_job(pool: &PgPool, tenant_id: Uuid, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query(
        r#"
        SELECT jsonb_build_object('id', id, 'state', state, 'lane', argus_job_lane(kind, payload), 'attempts', attempts, 'max_attempts', max_attempts,
                                  'last_error', last_error, 'created_at', created_at, 'run_at', run_at, 'dead_at', dead_at,
                                  'waiting_seconds', round(extract(epoch FROM now() - created_at)::numeric, 1)) AS v
        FROM jobs WHERE tenant_id = $1 AND project_id = $2 AND kind = 'process_event' AND payload ->> 'event_id' = $3::text
        ORDER BY id DESC LIMIT 1
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(event_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| r.get("v")))
}

/// This project's queued jobs per lane: queued, due, running, the oldest due job's age.
pub async fn project_lanes(pool: &PgPool, tenant_id: Uuid, project_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('lane', argus_job_lane(kind, payload),
                 'queued', count(*) FILTER (WHERE state = 'queued'),
                 'due', count(*) FILTER (WHERE state = 'queued' AND run_at <= now()),
                 'running', count(*) FILTER (WHERE state = 'running'),
                 'retrying', count(*) FILTER (WHERE state = 'queued' AND attempts > 0),
                 'oldest_due_age_seconds', round(extract(epoch FROM now() - min(run_at) FILTER (WHERE state = 'queued' AND run_at <= now()))::numeric, 1),
                 'last_error', (array_agg(last_error ORDER BY id DESC) FILTER (WHERE state = 'queued' AND last_error IS NOT NULL))[1]) AS v
        FROM jobs WHERE tenant_id = $1 AND project_id = $2 AND state IN ('queued', 'running')
        GROUP BY argus_job_lane(kind, payload) ORDER BY 1
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(|r| r.get("v")).collect())
}
