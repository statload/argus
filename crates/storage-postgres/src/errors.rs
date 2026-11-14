//! Processing-side writes: derived frames, issue assignment, session/release rollups.
//! All of these run inside the worker's per-job tenant transaction.

use argus_domain::derived::Derived;
use argus_domain::fingerprint::Fingerprint;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::regressions::{self, Scope};
use crate::{Result, Tx};

#[derive(Debug, Clone)]
pub struct ErrorEventRow {
    pub event_id: Uuid,
    pub received_at: DateTime<Utc>,
    pub occurred_at: DateTime<Utc>,
    pub kind: String,
    pub session_id: Option<Uuid>,
    pub subject_id: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub platform: Option<String>,
    pub artifact_set_id: Option<String>,
    /// Business operation the error happened in (`startOperation`), when the SDK reported one.
    pub operation_id: Option<Uuid>,
    pub payload: Value,
    pub derived_version: i32,
    pub issue_id: Option<Uuid>,
    /// The fingerprint and grouping version the event was last grouped with.
    pub fingerprint: Option<String>,
    pub grouping_version: Option<i32>,
    /// The canary ingest recognised this event as (docs/adr/0038).
    pub canary_id: Option<Uuid>,
}

impl ErrorEventRow {
    /// The release scope the event counts towards; `None` for events without a release.
    pub fn scope(&self) -> Option<Scope<'_>> {
        Scope::of(self.release.as_deref(), self.environment.as_deref(), self.platform.as_deref())
    }

    /// The grouping version the event keeps (docs/adr/0035): the one it was grouped with; an
    /// event grouped before versions were recorded was grouped with version 1. `None` for an
    /// event never grouped: it takes the project's current version.
    pub fn grouped_with(&self) -> Option<i32> {
        self.grouping_version.or(self.fingerprint.as_ref().map(|_| 1))
    }
}

/// Loads (and row-locks) the error projection of an event.
pub async fn load_error_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<ErrorEventRow>> {
    let row = sqlx::query(
        "SELECT event_id, received_at, occurred_at, kind, session_id, subject_id, release, environment, platform,
                artifact_set_id, payload, derived_version, issue_id, fingerprint, grouping_version, canary_id,
                CASE WHEN payload ->> 'operation_id' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                     THEN (payload ->> 'operation_id')::uuid END AS operation_id
         FROM error_events WHERE project_id = $1 AND event_id = $2 FOR UPDATE",
    )
    .bind(project_id)
    .bind(event_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| ErrorEventRow {
        event_id: r.get("event_id"),
        received_at: r.get("received_at"),
        occurred_at: r.get("occurred_at"),
        kind: r.get("kind"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        release: r.get("release"),
        environment: r.get("environment"),
        platform: r.get("platform"),
        artifact_set_id: r.get("artifact_set_id"),
        operation_id: r.get("operation_id"),
        payload: r.get("payload"),
        derived_version: r.get("derived_version"),
        issue_id: r.get("issue_id"),
        fingerprint: r.get("fingerprint"),
        grouping_version: r.get("grouping_version"),
        canary_id: r.get("canary_id"),
    }))
}

#[derive(Debug, Clone)]
pub struct TimelineRow {
    pub occurred_at: DateTime<Utc>,
    pub kind: String,
    pub session_id: Option<Uuid>,
    pub subject_id: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub platform: Option<String>,
    pub sequence: Option<i64>,
    pub sdk_dropped: i64,
    pub fatal: bool,
}

/// Minimal projection of any event for rollups. `received_at` routes to the partition.
pub async fn load_timeline_row(tx: &mut Tx, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Option<TimelineRow>> {
    let row = sqlx::query(
        r#"SELECT occurred_at, kind, session_id, subject_id, release, environment, platform, sequence,
                  CASE WHEN kind = 'health' AND jsonb_typeof(payload #> '{attributes,dropped}') = 'object'
                       THEN payload #> '{attributes,dropped}' END AS dropped,
                  (kind = 'crash' OR COALESCE((payload #>> '{exception,fatal}')::boolean, false)) AS fatal
           FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2"#,
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| TimelineRow {
        occurred_at: r.get("occurred_at"),
        kind: r.get("kind"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        release: r.get("release"),
        environment: r.get("environment"),
        platform: r.get("platform"),
        sequence: r.get("sequence"),
        // Only drops that can bias counts (docs/adr/0030): sampling and withheld consent drop a
        // session whole, suppressed repeats are copies (`argus_domain::drops`).
        sdk_dropped: r.get::<Option<serde_json::Value>, _>("dropped").as_ref().and_then(|d| d.as_object()).map_or(0, |d| {
            d.iter()
                .filter(|(reason, _)| argus_domain::drops::biases_counts(reason))
                .filter_map(|(_, n)| n.as_i64().or_else(|| n.as_str().and_then(|s| s.parse().ok())))
                .filter(|n| (0..1_000_000_000_000).contains(n))
                .sum()
        }),
        fatal: r.get("fatal"),
    }))
}

/// Idempotency ledger. Returns true when this (event, processor, version) is recorded for the
/// first time; false means the effects guarded by it were already applied.
pub async fn ledger_mark(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, processor: &str, version: i32) -> Result<bool> {
    let n = sqlx::query(
        "INSERT INTO processing_ledger (tenant_id, project_id, event_id, processor, processor_version)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(event_id)
    .bind(processor)
    .bind(version)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n == 1)
}

pub async fn rollup_session(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, session_id: Uuid, row: &TimelineRow, received_at: DateTime<Utc>) -> Result<()> {
    let is_error = row.kind == "error" || row.kind == "crash";
    // `prev` is the row as it was before this event: a session counts towards its release scope
    // once — when the row is created with a release, or when a release-less row first gets one.
    let r = sqlx::query(
        r#"
        WITH prev AS (SELECT release FROM sessions WHERE project_id = $2 AND session_id = $3)
        INSERT INTO sessions AS s (tenant_id, project_id, session_id, started_at, last_seen_at, platform, release,
                                   environment, subject_id, event_count, error_count, crashed, sdk_dropped, max_sequence)
        VALUES ($1, $2, $3, LEAST($4, $5), $5, $6, $7, $8, $9, 1, $10, $11, $12, $13)
        ON CONFLICT (project_id, session_id) DO UPDATE SET
          started_at   = LEAST(s.started_at, EXCLUDED.started_at),
          last_seen_at = GREATEST(s.last_seen_at, EXCLUDED.last_seen_at),
          platform     = COALESCE(s.platform, EXCLUDED.platform),
          release      = COALESCE(s.release, EXCLUDED.release),
          environment  = COALESCE(s.environment, EXCLUDED.environment),
          subject_id   = COALESCE(EXCLUDED.subject_id, s.subject_id),
          event_count  = s.event_count + 1,
          error_count  = s.error_count + EXCLUDED.error_count,
          crashed      = s.crashed OR EXCLUDED.crashed,
          sdk_dropped  = s.sdk_dropped + EXCLUDED.sdk_dropped,
          max_sequence = GREATEST(s.max_sequence, EXCLUDED.max_sequence)
        RETURNING s.release, s.environment, s.platform,
                  -- xmax = 0 only on a real insert: two workers racing on a new session count it once.
                  CASE WHEN EXISTS (SELECT 1 FROM prev) THEN (SELECT release FROM prev) IS NULL ELSE s.xmax = 0 END AS first_with_release
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(session_id)
    .bind(row.occurred_at)
    .bind(received_at)
    .bind(&row.platform)
    .bind(&row.release)
    .bind(&row.environment)
    .bind(&row.subject_id)
    .bind(i64::from(is_error))
    .bind(row.fatal)
    .bind(row.sdk_dropped)
    .bind(row.sequence)
    .fetch_one(&mut **tx)
    .await?;
    let (release, environment, platform): (Option<String>, Option<String>, Option<String>) = (r.get("release"), r.get("environment"), r.get("platform"));
    if r.get::<bool, _>("first_with_release")
        && let Some(scope) = Scope::of(release.as_deref(), environment.as_deref(), platform.as_deref())
    {
        regressions::count_session(tx, tenant_id, project_id, &scope, received_at).await?;
    }
    Ok(())
}

/// Tracks release first/last seen. Every event of a release calls this, so it must not lock the
/// row when there is nothing to write: `INSERT … ON CONFLICT DO UPDATE … WHERE` locks the
/// conflicting row even when its WHERE is false, and holds the lock to the end of the event's
/// transaction — every worker then queued on one row per release (measured with flow events,
/// docs/STATUS.md). So the row is read first without a lock; it is written (and locked) only
/// when it is missing or `at` moves it — at most about once a minute for a busy release.
pub async fn touch_release(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, release: &str, at: DateTime<Utc>) -> Result<()> {
    let current =
        sqlx::query("SELECT first_seen_at <= $3 AND last_seen_at >= $3 - interval '1 minute' AS fresh FROM releases WHERE project_id = $1 AND release = $2")
            .bind(project_id)
            .bind(release)
            .bind(at)
            .fetch_optional(&mut **tx)
            .await?;
    if current.is_some_and(|r| r.get::<bool, _>("fresh")) {
        return Ok(());
    }
    sqlx::query(
        r#"
        INSERT INTO releases AS r (tenant_id, project_id, release, first_seen_at, last_seen_at)
        VALUES ($1, $2, $3, $4, $4)
        ON CONFLICT (project_id, release) DO UPDATE SET
          first_seen_at = LEAST(r.first_seen_at, EXCLUDED.first_seen_at),
          last_seen_at  = GREATEST(r.last_seen_at, EXCLUDED.last_seen_at)
        WHERE r.first_seen_at > EXCLUDED.first_seen_at OR r.last_seen_at < EXCLUDED.last_seen_at - interval '1 minute'
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(release)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Stores the derived view and replaces the artifact wait keys. Raw payload is never touched.
pub async fn save_derived(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, derived: &Derived) -> Result<()> {
    sqlx::query(
        "UPDATE error_events SET derived = $3, derived_version = $4, symbolication_status = $5, processed_at = now()
         WHERE project_id = $1 AND event_id = $2",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(serde_json::to_value(derived)?)
    .bind(derived.derived_version)
    .bind(derived.status.as_str())
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM error_event_waits WHERE project_id = $1 AND event_id = $2").bind(project_id).bind(event_id).execute(&mut **tx).await?;
    if !derived.waiting_on.is_empty() {
        sqlx::query(
            "INSERT INTO error_event_waits (tenant_id, project_id, event_id, wait_key)
             SELECT $1, $2, $3, k FROM unnest($4::text[]) AS k ON CONFLICT DO NOTHING",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(event_id)
        .bind(&derived.waiting_on)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Queues reprocessing for every event parked on one of `keys`. Returns the number of jobs.
pub async fn enqueue_reprocess_for_keys(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, keys: &[String]) -> Result<u64> {
    let n = sqlx::query(
        r#"
        INSERT INTO jobs (tenant_id, project_id, kind, payload)
        SELECT $1, $2, 'process_event',
               jsonb_build_object('event_id', e.event_id, 'received_at', e.received_at, 'kind', e.kind, 'reprocess', true)
        FROM error_events e
        WHERE e.project_id = $2
          AND e.event_id IN (SELECT w.event_id FROM error_event_waits w WHERE w.project_id = $2 AND w.wait_key = ANY($3))
          -- Idempotent: an event already queued for (re)processing is not queued twice, so a
          -- repeated finalize or two sets finalized together add at most one job per waiting event.
          -- A RUNNING job may have read the artifacts before this finalize, so it does not count.
          AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.project_id = $2 AND j.kind = 'process_event' AND j.state = 'queued'
                            AND j.payload ->> 'event_id' = e.event_id::text)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(keys)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueAssignment {
    pub issue_id: Uuid,
    pub created: bool,
    pub regressed: bool,
    /// The event previously counted towards another issue and was moved.
    pub moved_from: Option<Uuid>,
    /// The event's release shows this issue for the first time.
    pub first_in_release: bool,
    /// The issue was created now as a split of this older-version issue (docs/adr/0035): the
    /// same event would have joined it under the version it was created with.
    pub split_from: Option<Uuid>,
    /// This event's fingerprint was attached now to the older-version issue it continues.
    pub adopted: bool,
}

pub struct IssueInput<'a> {
    pub fingerprint: &'a Fingerprint,
    pub provisional: bool,
    pub level: &'a str,
    /// The same event's fingerprint under the version before (v1, for a v2 event) when it
    /// differs: the issue the event would have joined there is the new one's predecessor.
    pub predecessor: Option<&'a Fingerprint>,
}

/// The live issue that owns `hash` (following merge aliases), if any.
async fn issue_of(tx: &mut Tx, project_id: Uuid, hash: &str) -> Result<Option<Uuid>> {
    Ok(sqlx::query(
        "SELECT COALESCE(i.merged_into, i.id) AS issue_id
         FROM issue_fingerprints f JOIN issues i ON i.id = f.issue_id
         WHERE f.project_id = $1 AND f.fingerprint = $2",
    )
    .bind(project_id)
    .bind(hash)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| r.get("issue_id")))
}

async fn insert_fingerprint(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, fp: &Fingerprint, issue_id: Uuid, provisional: bool) -> Result<()> {
    sqlx::query(
        "INSERT INTO issue_fingerprints (tenant_id, project_id, fingerprint, grouping_version, issue_id, provisional, components)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&fp.hash)
    .bind(fp.grouping_version)
    .bind(issue_id)
    .bind(provisional)
    .bind(serde_json::to_value(&fp.components)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What grouping an event with `fp` (and, under a newer version, the same event's older
/// fingerprint `predecessor`) will do: decided under the fingerprint's creation lock, as
/// [`assign_issue`] decides it (the flood caps ask before; docs/adr/0034, 0035).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Creation {
    /// The fingerprint has its issue.
    Exists,
    /// It continues the older version's issue: no new issue.
    Continues(Uuid),
    /// A new issue, split from the older version's issue when there is one.
    Creates { split_from: Option<Uuid> },
}

pub async fn creation(tx: &mut Tx, project_id: Uuid, fp: &Fingerprint, predecessor: Option<&Fingerprint>) -> Result<Creation> {
    if issue_of(tx, project_id, &fp.hash).await?.is_some() {
        return Ok(Creation::Exists);
    }
    let p = match predecessor {
        Some(old) => issue_of(tx, project_id, &old.hash).await?,
        None => None,
    };
    Ok(match p {
        Some(p) if continues(tx, project_id, p, fp).await? => Creation::Continues(p),
        split_from => Creation::Creates { split_from },
    })
}

/// What a fingerprint seen for the first time under a newer version does when the event's
/// fingerprint under the older version has an issue `predecessor` (docs/adr/0035):
/// * the predecessor CONTINUES under the new fingerprint when it was about this failure: the
///   event that opened it (its earliest retained occurrence, which gave it its title) has this
///   fingerprint under the new version too — or, with no occurrence retained, when no newer
///   fingerprint joined it yet. An issue that never merged two failures just keeps going.
/// * otherwise the failure is SPLIT out into a new issue linked to the predecessor.
async fn continues(tx: &mut Tx, project_id: Uuid, predecessor: Uuid, fp: &Fingerprint) -> Result<bool> {
    // One decision at a time per predecessor: the fallback below reads what others attached.
    sqlx::query("SELECT 1 FROM issues WHERE id = $1 FOR UPDATE").bind(predecessor).execute(&mut **tx).await?;
    match crate::grouping::anchor_hash(tx, project_id, predecessor, fp.grouping_version).await? {
        Some(anchor) => Ok(anchor == fp.hash),
        None => {
            let joined: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM issue_fingerprints WHERE project_id = $1 AND issue_id = $2 AND grouping_version >= $3)")
                    .bind(project_id)
                    .bind(predecessor)
                    .bind(fp.grouping_version)
                    .fetch_one(&mut **tx)
                    .await?;
            Ok(!joined)
        }
    }
}

/// Assigns the event to the issue owning `fingerprint`, creating the issue if needed, and keeps
/// occurrence counts exact under retries and reprocessing:
/// * the occurrence row is keyed by event id, so replays never add a second occurrence;
/// * if reprocessing changes the fingerprint, the occurrence moves and both counters reconcile.
pub async fn assign_issue(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, ev: &ErrorEventRow, input: &IssueInput<'_>) -> Result<IssueAssignment> {
    let fp = input.fingerprint;
    // Serialize creators of the same fingerprint; different fingerprints do not contend.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(format!("{project_id}:{}", fp.hash)).execute(&mut **tx).await?;

    // Seen for the first time under this version: the issue the same event would have joined
    // under the older version, when it has one, continues or is split from.
    let mut split_from = None;
    let mut adopted = false;
    let (issue_id, created) = match creation(tx, project_id, fp, input.predecessor).await? {
        Creation::Exists => (issue_of(tx, project_id, &fp.hash).await?.expect("fingerprint has its issue under its creation lock"), false),
        Creation::Continues(p) => {
            insert_fingerprint(tx, tenant_id, project_id, fp, p, input.provisional).await?;
            adopted = true;
            (p, false)
        }
        Creation::Creates { split_from: predecessor } => {
            let short_id: i64 = sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
                .bind(project_id)
                .fetch_one(&mut **tx)
                .await?
                .get("issue_counter");
            let id = Uuid::now_v7();
            // A split inherits its predecessor's state: an open issue stays the one people look
            // at (no second "new issue"), a resolved one stays resolved in the same release, so
            // that this occurrence regresses it exactly when it would have regressed the old one
            // (the fix's verification stays with the predecessor, which the regression reaches too).
            sqlx::query(
                "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, platform, provisional,
                                     grouping_version, first_seen_at, last_seen_at, first_occurred_at, last_occurred_at, first_release, last_release,
                                     predecessor_id, state, resolved_at, resolved_in_release)
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, $13, $13, $14, $14,
                        p.id, COALESCE(p.state, 'new'), p.resolved_at, p.resolved_in_release
                 FROM (SELECT 1) one LEFT JOIN issues p ON p.id = $15",
            )
            .bind(id)
            .bind(tenant_id)
            .bind(project_id)
            .bind(short_id)
            .bind(&fp.title)
            .bind(&fp.culprit)
            .bind(&fp.error_type)
            .bind(input.level)
            .bind(&ev.platform)
            .bind(input.provisional)
            .bind(fp.grouping_version)
            .bind(ev.received_at)
            .bind(ev.occurred_at)
            .bind(&ev.release)
            .bind(predecessor)
            .execute(&mut **tx)
            .await?;
            insert_fingerprint(tx, tenant_id, project_id, fp, id, input.provisional).await?;
            split_from = predecessor;
            (id, true)
        }
    };

    let previous: Option<Uuid> = sqlx::query("SELECT issue_id FROM issue_occurrences WHERE project_id = $1 AND event_id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(ev.event_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| r.get("issue_id"));

    let mut regressed = false;
    let mut moved_from = None;
    let mut first_in_release = false;
    match previous {
        Some(prev) if prev == issue_id => {}
        Some(prev) => {
            sqlx::query("UPDATE issue_occurrences SET issue_id = $3 WHERE project_id = $1 AND event_id = $2")
                .bind(project_id)
                .bind(ev.event_id)
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
            // The old issue loses the occurrence. An emptied provisional issue becomes an alias
            // of the issue its events moved to, so its URL keeps resolving.
            sqlx::query(
                "UPDATE issues SET occurrence_count = GREATEST(occurrence_count - 1, 0),
                        merged_into = CASE WHEN occurrence_count <= 1 AND provisional THEN $2 ELSE merged_into END
                 WHERE id = $1",
            )
            .bind(prev)
            .bind(issue_id)
            .execute(&mut **tx)
            .await?;
            bump_issue(tx, issue_id, ev).await?;
            if let Some(scope) = ev.scope() {
                regressions::remove_occurrence(tx, project_id, &scope, prev, ev.session_id).await?;
                first_in_release = regressions::record_occurrence(tx, tenant_id, project_id, &scope, issue_id, ev).await?;
            }
            moved_from = Some(prev);
        }
        None => {
            sqlx::query(
                "INSERT INTO issue_occurrences (tenant_id, project_id, event_id, issue_id, occurred_at, received_at, release, environment, session_id, subject_id,
                                                platform, operation_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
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
            .bind(ev.operation_id)
            .execute(&mut **tx)
            .await?;
            regressed = maybe_regress(tx, project_id, issue_id, ev).await?;
            if regressed && let Some(p) = split_from {
                // Under the old grouping this occurrence would have regressed the predecessor:
                // it does, so the predecessor's fix verification sees the recurrence.
                maybe_regress(tx, project_id, p, ev).await?;
            }
            bump_issue(tx, issue_id, ev).await?;
            if let Some(scope) = ev.scope() {
                first_in_release = regressions::record_occurrence(tx, tenant_id, project_id, &scope, issue_id, ev).await?;
                if regressed {
                    // The release that brought a fixed issue back: a fact, recorded as it happens.
                    regressions::mark_regressed(tx, project_id, &scope, issue_id, ev.event_id).await?;
                }
            }
        }
    }

    sqlx::query("UPDATE error_events SET issue_id = $3, fingerprint = $4, provisional = $5, grouping_version = $6 WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(ev.event_id)
        .bind(issue_id)
        .bind(&fp.hash)
        .bind(input.provisional)
        .bind(fp.grouping_version)
        .execute(&mut **tx)
        .await?;

    Ok(IssueAssignment { issue_id, created, regressed, moved_from, first_in_release, split_from, adopted })
}

async fn bump_issue(tx: &mut Tx, issue_id: Uuid, ev: &ErrorEventRow) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE issues SET
          occurrence_count  = occurrence_count + 1,
          first_seen_at     = LEAST(first_seen_at, $2),
          last_seen_at      = GREATEST(last_seen_at, $2),
          first_occurred_at = LEAST(first_occurred_at, $3),
          last_release      = CASE WHEN $3 >= last_occurred_at AND $4::text IS NOT NULL THEN $4 ELSE last_release END,
          first_release     = CASE WHEN $3 < first_occurred_at AND $4::text IS NOT NULL THEN $4 ELSE first_release END,
          last_occurred_at  = GREATEST(last_occurred_at, $3)
        WHERE id = $1
        "#,
    )
    .bind(issue_id)
    .bind(ev.received_at)
    .bind(ev.occurred_at)
    .bind(&ev.release)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// resolved → regressed only for an occurrence that happened after the resolution AND does not
/// come from a release older than the one the fix shipped in. A late upload from an old offline
/// build is not a regression (RFC §16).
async fn maybe_regress(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, ev: &ErrorEventRow) -> Result<bool> {
    let n = sqlx::query(
        r#"
        UPDATE issues i SET state = 'regressed'
        WHERE i.id = $1 AND i.state = 'resolved' AND i.resolved_at IS NOT NULL AND $3 > i.resolved_at
          AND (
            i.resolved_in_release IS NULL OR $4::text IS NULL OR $4 = i.resolved_in_release
            OR COALESCE((SELECT r.first_seen_at FROM releases r WHERE r.project_id = $2 AND r.release = $4), $3)
               >= COALESCE((SELECT r.first_seen_at FROM releases r WHERE r.project_id = $2 AND r.release = i.resolved_in_release), '-infinity')
          )
        "#,
    )
    .bind(issue_id)
    .bind(project_id)
    .bind(ev.occurred_at)
    .bind(&ev.release)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Whether the run that produced a native crash report already delivered a fatal JS error event.
/// React Native turns a fatal JS exception into a native abort (`RCTFatalException`), so the
/// crash collector reports the same failure a second time from the native side.
pub async fn run_has_fatal_js_error(tx: &mut Tx, project_id: Uuid, process_run_id: Uuid, since: DateTime<Utc>) -> Result<bool> {
    let row = sqlx::query(
        "SELECT 1 AS x FROM events
         WHERE project_id = $1 AND process_run_id = $2 AND received_at >= $3 AND kind = 'error'
           AND COALESCE((payload #>> '{exception,fatal}')::boolean, false)
         LIMIT 1",
    )
    .bind(project_id)
    .bind(process_run_id)
    .bind(since)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

/// Queues the crash events of one process run that only wrap a fatal JS exception (iOS
/// `RCTFatalException…`, Android `com.facebook.react.common.JavascriptException`) and still count
/// as crashes, so that reprocessing demotes them now that the JS error of that run exists.
/// Idempotent like `enqueue_reprocess_for_keys`: an event already queued is not queued twice.
pub async fn enqueue_reprocess_js_fatal_wrappers(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, process_run_id: Uuid, since: DateTime<Utc>) -> Result<u64> {
    let n = sqlx::query(
        r#"
        INSERT INTO jobs (tenant_id, project_id, kind, payload)
        SELECT $1, $2, 'process_event',
               jsonb_build_object('event_id', e.event_id, 'received_at', e.received_at, 'kind', e.kind, 'reprocess', true)
        FROM error_events e
        WHERE e.project_id = $2 AND e.kind = 'crash'
          AND e.event_id IN (SELECT ev.event_id FROM events ev
                             WHERE ev.tenant_id = $1 AND ev.project_id = $2 AND ev.process_run_id = $3
                               AND ev.occurred_at >= $4 AND ev.kind = 'crash')
          AND e.derived #>> '{crash,classification}' = 'crash'
          AND (e.derived #>> '{exceptions,0,type}' LIKE 'RCTFatalException%'
               OR e.derived #>> '{exceptions,0,type}' = 'com.facebook.react.common.JavascriptException')
          AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.project_id = $2 AND j.kind = 'process_event' AND j.state = 'queued'
                            AND j.payload ->> 'event_id' = e.event_id::text)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(process_run_id)
    .bind(since)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

/// Queues every retained error/crash event of a project for reprocessing (after a processor
/// upgrade, for example). Raw events are untouched; derived output gets a new version and
/// occurrence counts stay exact. Returns the number of jobs queued.
pub async fn enqueue_reprocess_all(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, only_status: Option<&str>) -> Result<u64> {
    let n = sqlx::query(
        r#"
        INSERT INTO jobs (tenant_id, project_id, kind, payload)
        SELECT $1, $2, 'process_event',
               jsonb_build_object('event_id', e.event_id, 'received_at', e.received_at, 'kind', e.kind, 'reprocess', true)
        FROM error_events e
        WHERE e.project_id = $2 AND ($3::text IS NULL OR e.symbolication_status = $3)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(only_status)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

/// Removes an event's occurrence (used when reprocessing reclassifies it as an observation).
/// The issue's counter follows; an issue left without occurrences drops out of the lists.
pub async fn unassign_issue(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Uuid>> {
    let row =
        sqlx::query("DELETE FROM issue_occurrences WHERE project_id = $1 AND event_id = $2 RETURNING issue_id, release, environment, platform, session_id")
            .bind(project_id)
            .bind(event_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(row) = row else { return Ok(None) };
    let issue_id: Uuid = row.get("issue_id");
    let (release, environment, platform): (Option<String>, Option<String>, Option<String>) = (row.get("release"), row.get("environment"), row.get("platform"));
    if let Some(scope) = Scope::of(release.as_deref(), environment.as_deref(), platform.as_deref()) {
        regressions::remove_occurrence(tx, project_id, &scope, issue_id, row.get("session_id")).await?;
    }
    sqlx::query("UPDATE issues SET occurrence_count = GREATEST(occurrence_count - 1, 0) WHERE id = $1").bind(issue_id).execute(&mut **tx).await?;
    sqlx::query("UPDATE error_events SET issue_id = NULL, fingerprint = NULL WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(event_id)
        .execute(&mut **tx)
        .await?;
    Ok(Some(issue_id))
}
