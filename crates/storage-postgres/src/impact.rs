//! Impact of an issue, or of a set of issues in one release: affected subjects, sessions and
//! business operations (docs/adr/0007).
//!
//! Counts come from the occurrence ledger (one row per error event, exact under retries), so
//! they are bounded by the issue and the time window, never by the size of `events`. Operation
//! names and outcomes are the only part read from the timeline, by operation id.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

pub const MAX_IMPACT_RELEASES: i64 = 20;
/// Distinct operations whose name and outcome are looked up per query (newest first).
pub const MAX_RESOLVED_OPERATIONS: i64 = 2000;
pub const MAX_OPERATION_NAMES: i64 = 50;

#[derive(Debug, Clone, Copy)]
pub struct ImpactFilter<'a> {
    pub issue_ids: &'a [Uuid],
    /// Only occurrences reported by this release.
    pub release: Option<&'a str>,
    /// Window on the occurrence time (client clock, like every occurrence query).
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

/// Distinct sessions and subjects with an occurrence, what could not be attributed, and the
/// split per release (and per issue when several are given).
pub async fn affected(tx: &mut Tx, project_id: Uuid, f: &ImpactFilter<'_>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH occ AS (
          SELECT o.issue_id, o.session_id, o.subject_id, o.operation_id, o.release, o.occurred_at
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id = ANY($2) AND o.occurred_at >= $3 AND o.occurred_at <= $4
            AND ($5::text IS NULL OR o.release = $5)
        ), sess AS (
          SELECT session_id, bool_or(subject_id IS NOT NULL) AS identified FROM occ WHERE session_id IS NOT NULL GROUP BY session_id
        )
        SELECT jsonb_build_object(
          'occurrences', (SELECT count(*) FROM occ),
          'sessions', (SELECT count(*) FROM sess),
          'subjects', (SELECT count(DISTINCT subject_id) FROM occ),
          'anonymous_sessions', (SELECT count(*) FROM sess WHERE NOT identified),
          'occurrences_without_subject', (SELECT count(*) FROM occ WHERE subject_id IS NULL),
          'occurrences_without_session', (SELECT count(*) FROM occ WHERE session_id IS NULL),
          'sessions_with_sdk_drops', (SELECT count(*) FROM sessions s JOIN sess USING (session_id) WHERE s.project_id = $1 AND s.sdk_dropped > 0),
          'operations', (SELECT count(DISTINCT operation_id) FROM occ),
          'occurrences_with_operation', (SELECT count(*) FROM occ WHERE operation_id IS NOT NULL),
          'first_seen_at', (SELECT min(occurred_at) FROM occ),
          'last_seen_at', (SELECT max(occurred_at) FROM occ),
          'releases', (SELECT count(DISTINCT COALESCE(release, '')) FROM occ),
          'by_release', COALESCE((SELECT jsonb_agg(x.j ORDER BY x.n DESC, x.release) FROM (
              SELECT jsonb_build_object('release', release, 'occurrences', count(*), 'sessions', count(DISTINCT session_id),
                                        'subjects', count(DISTINCT subject_id), 'first_seen_at', min(occurred_at), 'last_seen_at', max(occurred_at)) AS j,
                     count(*) AS n, release
              FROM occ GROUP BY release ORDER BY count(*) DESC, release LIMIT $6) x), '[]'::jsonb),
          'by_issue', CASE WHEN cardinality($2::uuid[]) > 1 THEN COALESCE((SELECT jsonb_agg(x.j ORDER BY x.n DESC) FROM (
              SELECT jsonb_build_object('issue_id', issue_id, 'occurrences', count(*), 'sessions', count(DISTINCT session_id),
                                        'subjects', count(DISTINCT subject_id)) AS j, count(*) AS n
              FROM occ GROUP BY issue_id) x), '[]'::jsonb) END
        )
        "#,
    )
    .bind(project_id)
    .bind(f.issue_ids)
    .bind(f.from)
    .bind(f.to)
    .bind(f.release)
    .bind(MAX_IMPACT_RELEASES)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Business operations (`startOperation`) in which the occurrences happened, by name: how many
/// distinct operations, how they ended, and whether the SDK marked them critical.
///
/// The ledger knows the operation id; its name, `critical` flag and outcome come from the
/// operation's own domain events (`<name>.started|completed|failed|cancelled`), which share the
/// timeline's retention and its sampling. `timeline_since` bounds that lookup.
pub async fn affected_operations(tx: &mut Tx, project_id: Uuid, f: &ImpactFilter<'_>, timeline_since: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH ops AS (
          SELECT o.operation_id, count(*) AS occurrences
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id = ANY($2) AND o.occurred_at >= $3 AND o.occurred_at <= $4
            AND ($5::text IS NULL OR o.release = $5) AND o.operation_id IS NOT NULL
          GROUP BY o.operation_id ORDER BY max(o.occurred_at) DESC LIMIT $6
        ), named AS (
          SELECT ops.operation_id, ops.occurrences,
                 max(regexp_replace(e.name, '\.(started|completed|failed|cancelled)$', ''))
                   FILTER (WHERE e.name ~ '\.(started|completed|failed|cancelled)$') AS name,
                 max(e.outcome) FILTER (WHERE e.name ~ '\.(completed|failed|cancelled)$' AND e.outcome IN ('ok', 'error', 'cancelled')) AS outcome,
                 COALESCE(bool_or(e.payload #> '{attributes,critical}' = 'true'::jsonb), false) AS critical
          FROM ops
          LEFT JOIN events e ON e.project_id = $1 AND e.operation_id = ops.operation_id AND e.kind = 'domain' AND e.received_at >= $7
          GROUP BY ops.operation_id, ops.occurrences
        )
        SELECT jsonb_build_object(
          'resolved', (SELECT count(*) FROM named),
          'unnamed', (SELECT count(*) FROM named WHERE name IS NULL),
          'names', (SELECT count(DISTINCT name) FROM named),
          'by_name', COALESCE((SELECT jsonb_agg(x.j ORDER BY x.critical DESC, x.operations DESC, x.name) FROM (
              SELECT jsonb_build_object(
                       'name', name, 'critical', bool_or(critical), 'operations', count(*), 'occurrences', sum(occurrences)::bigint,
                       'outcomes', jsonb_build_object(
                           'ok', count(*) FILTER (WHERE outcome = 'ok'), 'error', count(*) FILTER (WHERE outcome = 'error'),
                           'cancelled', count(*) FILTER (WHERE outcome = 'cancelled'), 'unknown', count(*) FILTER (WHERE outcome IS NULL))) AS j,
                     bool_or(critical) AS critical, count(*) AS operations, name
              FROM named WHERE name IS NOT NULL
              GROUP BY name ORDER BY bool_or(critical) DESC, count(*) DESC, name LIMIT $8) x), '[]'::jsonb)
        )
        "#,
    )
    .bind(project_id)
    .bind(f.issue_ids)
    .bind(f.from)
    .bind(f.to)
    .bind(f.release)
    .bind(MAX_RESOLVED_OPERATIONS)
    .bind(timeline_since)
    .bind(MAX_OPERATION_NAMES)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}
