//! "Why does Argus not show my error?" — the server's vantage point of the integration
//! diagnosis (docs/adr/0022, G5).
//!
//! `GET /api/v1/projects/{p}/diagnose[?event_id=&release=&platform=&environment=&session_id=&minutes=&from=&to=]`
//!
//! One answer, `argus.diagnosis` v1 in `data`: every check of the path an event takes — the
//! credential, arrival, what ingest refused or dropped, the queue and the worker, dead letters,
//! the issue's state, symbolication, the browser / app → backend trace, what the SDKs report about
//! themselves, the client clocks — each with `pass`, `fail`, `warn` or `unknown`, its evidence,
//! and for every fail / warn a cause and a fix step. Windows are server receive time, so a
//! skewed client clock cannot hide an event from the diagnosis (it is reported instead).
//!
//! Read-only, read key or dashboard session, one project. Why an error is not symbolicated is
//! the artifact diagnosis report (`symbolication_report`, G7), run for the event asked about and
//! for the newest event of each unresolved group; this answer quotes its first unresolved lookup.

pub mod ledger;

use argus_storage_postgres::diagnosis::{self as store, Scope};
use argus_storage_postgres::quota as quota_store;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, TIMELINE_RETENTION_DAYS, flush_drop_counters, minute_floor};

pub const DIAGNOSIS_SCHEMA: &str = "argus.diagnosis";
pub const DIAGNOSIS_VERSION: u32 = 1;
/// A due job older than this means no worker is taking jobs of its lane fast enough.
pub const LAG_THRESHOLD_SECS: f64 = 60.0;
/// A client clock further off than this is reported.
pub const SKEW_THRESHOLD_SECS: f64 = 300.0;
const DEFAULT_MINUTES: i64 = 60;

pub fn router() -> Router<SharedState> {
    Router::new().route("/projects/{project}/diagnose", get(diagnose))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Warn,
    Fail,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub status: Status,
    /// One sentence: what was found.
    pub summary: String,
    pub evidence: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl Check {
    fn new(id: &'static str, title: &'static str, status: Status, summary: impl Into<String>, evidence: Value) -> Self {
        Check { id, title, status, summary: summary.into(), evidence, cause: None, fix: None }
    }
    fn because(mut self, cause: impl Into<String>, fix: impl Into<String>) -> Self {
        self.cause = Some(cause.into());
        self.fix = Some(fix.into());
        self
    }
}

#[derive(Deserialize, Default)]
pub struct DiagnoseParams {
    pub event_id: Option<String>,
    pub release: Option<String>,
    pub platform: Option<String>,
    pub environment: Option<String>,
    pub session_id: Option<String>,
    /// The last N minutes (default 60, at most the timeline retention).
    pub minutes: Option<i64>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
}

async fn diagnose(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    Query(p): Query<DiagnoseParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(run(&state, &access.project, &p).await?.into_json())
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(200).collect())
}

fn ago(secs: f64) -> String {
    let s = secs.abs().round() as i64;
    match s {
        0..=89 => format!("{s} s"),
        90..=5399 => format!("{} min", (s + 30) / 60),
        _ => format!("{} h {} min", s / 3600, (s % 3600) / 60),
    }
}

/// The env variable that sizes a lane (`argus worker`).
fn lane_env(lane: &str) -> &'static str {
    match lane {
        "symbolication" => "ARGUS_WORKER_SYMBOLICATION_CONCURRENCY",
        "alert" => "ARGUS_WORKER_ALERT_CONCURRENCY",
        "triage" => "ARGUS_WORKER_TRIAGE_CONCURRENCY",
        "background" => "ARGUS_WORKER_BACKGROUND_CONCURRENCY",
        _ => "ARGUS_WORKER_CONCURRENCY",
    }
}

/// Cause and fix of one ingest answer, by its reason (wire-v1 results and request errors).
pub fn reason_fix(reason: &str, detail: Option<&str>, project: &str) -> (String, String) {
    let d = detail.map(|d| format!(" ({d})")).unwrap_or_default();
    let settings = format!("PUT /api/v1/projects/{project}/settings/ingest (admin key; GET shows the current limits)");
    let (base, kind) = reason.split_once(':').unwrap_or((reason, ""));
    match base {
        "quota_exceeded" => (
            format!("the project's per-minute limit was reached and ingest dropped the event{d}"),
            format!("raise the limit (`max_errors_per_minute` for errors, `max_events_per_minute` / `max_per_kind_per_minute` for telemetry) with {settings}, or find what floods the project"),
        ),
        "sampled" => (
            format!("the project's server-side sample rate dropped the event{d}; errors and crashes are never sampled"),
            format!("raise `sample_rates.<kind>` (1 keeps every event) with {settings}"),
        ),
        "budget" => (
            format!("the project's event budget for the day or month is nearly used up, so ingest dropped timeline events, least useful first{d}; errors and crashes are always kept"),
            format!("raise or remove the budget with PUT /api/v1/projects/{project}/settings/event-budget (GET shows its usage), or sample the noisiest issue or event kind"),
        ),
        "revoked_key" => (
            format!("the app sends a revoked {kind} key{d}"),
            "create a new ingest key (`argus key --kind ingest --project …`) and put it into the DSN the app is built / started with".into(),
        ),
        "expired_key" => (
            format!("the app sends an expired {kind} key{d}: its expiry passed, or it was rotated and the grace period ended"),
            "put the project's current ingest key into the DSN (`argus keys list --project …` shows which are live; `argus keys rotate` issues one)".into(),
        ),
        "wrong_key_kind" => (
            format!("the app's DSN holds {} {kind} key, not an ingest key{d}", if kind.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" }),
            "use the project's ingest key (prefix argus_pk_, printed by `argus bootstrap` as DSN) in the DSN; upload / read / admin keys are secrets and must never ship in an app".into(),
        ),
        "invalid_schema" | "unsupported_kind" => (
            format!("ingest refused the event as malformed{d}"),
            "update the SDK (an old or patched SDK, or a hand-built event, sends what wire-v1 does not accept); `beforeSend` must return an event of the same shape".into(),
        ),
        "too_large" => (format!("the event or batch is larger than ingest accepts{d}"), "send less in attributes / breadcrumbs; the SDKs trim to the limits by themselves, so this is a custom transport or a modified event".into()),
        "too_old" => (
            format!("the event's occurred_at is older than the dedup window{d}: a client clock far behind, or a device that held the event for weeks"),
            "fix the device / server clock (NTP); events older than the window cannot be accepted safely".into(),
        ),
        "subject_deleted" => (
            format!("the event names a subject whose data was deleted on request{d}"),
            "nothing to fix: a deleted user's late events are refused on purpose. Identify the user under a new subject id if they came back".into(),
        ),
        "duplicate_in_batch" => (format!("the same event id appeared twice in one batch{d}"), "a custom transport or a modified SDK repeats ids; event ids must be unique".into()),
        "duplicate" => ("the event id was already stored: this answer was for a retry (lost ACK) or a re-sent id".into(), "nothing to fix when it is a retry; if two different events share an id, the SDK's id generator is broken".into()),
        "invalid_batch" | "bad_encoding" | "unsupported_encoding" => (
            format!("ingest refused the whole request{d}"),
            "a proxy rewrites the body, or a custom transport sends something else than a wire-v1 batch (gzip or identity)".into(),
        ),
        "throttled" => (
            format!("the server's rate limit per project refused requests (HTTP 429){d}; the SDK retries them"),
            "raise ARGUS_INGEST_RATE / ARGUS_INGEST_BURST on the server if the traffic is legitimate".into(),
        ),
        "backpressure" => (
            format!("ingest answered 503 because the job queue is over ARGUS_MAX_QUEUED_JOBS{d}; the SDK retries"),
            "the worker is behind: see `processing` below (start / scale `argus worker`)".into(),
        ),
        "storage_unavailable" => (format!("the database was not reachable during ingest{d}; the SDK retries"), "check the server's database connection (`argus doctor`)".into()),
        _ => (format!("ingest answered `{reason}`{d}"), "see docs/protocol/wire-v1.md for this reason".into()),
    }
}

pub(crate) async fn run(state: &SharedState, project: &argus_storage_postgres::auth::Project, p: &DiagnoseParams) -> ApiResult<Envelope> {
    let now = Utc::now();
    let to = p.to.unwrap_or(now);
    let retention = Duration::days(TIMELINE_RETENTION_DAYS);
    let from = match p.from {
        Some(f) => f,
        None => to - Duration::minutes(p.minutes.unwrap_or(DEFAULT_MINUTES).clamp(1, retention.num_minutes())),
    }
    .max(now - retention);
    if from >= to {
        return Err(ApiError::bad_request("invalid_window", "from must be before to"));
    }
    let event_id = match non_empty(&p.event_id) {
        Some(s) => Some(Uuid::parse_str(&s).map_err(|_| ApiError::bad_request("invalid_event_id", "event_id must be a UUID"))?),
        None => None,
    };
    let session_id = match non_empty(&p.session_id) {
        Some(s) => Some(Uuid::parse_str(&s).map_err(|_| ApiError::bad_request("invalid_session_id", "session_id must be a UUID"))?),
        None => None,
    };
    let scope = Scope { release: non_empty(&p.release), platform: non_empty(&p.platform), environment: non_empty(&p.environment), session_id };
    let flush_warning = flush_drop_counters(state).await;

    let mut tx = state.db.tenant_tx(project.tenant_id).await?;
    let arrival = store::arrival(&mut tx, project.id, from, to, &scope).await?;
    let rejections = store::rejection_summary(&mut tx, project.id, minute_floor(from), to).await?;
    let drops = quota_store::drop_summary(&mut tx, project.id, minute_floor(from), to).await?;
    let settings = quota_store::get_ingest_settings(&mut tx, project.id).await?.unwrap_or(json!({}));
    let window = store::read_window(&mut tx, project.id, from, to, session_id).await?;
    let health = store::health_reports(&mut tx, project.id, &scope, &window).await?;
    let symbolication = store::symbolication(&mut tx, project.id, from, to, &scope).await?;
    let traces = store::trace_links(&mut tx, project.id, from, to, &scope, &window).await?;
    // Flood caps (docs/adr/0034 §1) and the artifact storage quota (§3).
    let floods = argus_storage_postgres::flood::windows(&mut tx, project.id, from, to, true).await?;
    let flood_caps = argus_storage_postgres::flood::caps(&mut tx, project.id).await?;
    let storage = argus_storage_postgres::artifacts::storage_usage(&mut tx, project.id).await?;
    let artifact_quota = argus_domain::artifact_quota::quota_of_ingest_settings(Some(&settings));
    let located = match event_id {
        Some(id) => store::locate_event(&mut tx, project.id, id).await?,
        None => None,
    };
    // The artifact diagnosis (G7) of the event asked about and of each unresolved group's newest.
    let mut report_ids: Vec<Uuid> = symbolication["unresolved"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["example_event_id"].as_str().and_then(|i| Uuid::parse_str(i).ok()))
        .collect();
    if let (Some(id), Some(_)) = (event_id, located.as_ref().filter(|l| !l["error"].is_null())) {
        report_ids.insert(0, id);
    }
    report_ids.dedup();
    let mut reports = Vec::new();
    for id in report_ids.iter().take(3) {
        if let Ok(r) = crate::symbolication_report::report(&mut tx, project.id, *id).await {
            reports.push(r);
        }
    }
    drop(tx);
    let lanes = store::project_lanes(state.db.pool(), project.tenant_id, project.id).await?;
    let all_lanes = state.db.lane_stats().await?;
    let dead = state.db.dead_jobs(Some(project.tenant_id), Some(project.id), None, 20).await?;
    let event_job = match event_id {
        Some(id) => store::event_job(state.db.pool(), project.tenant_id, project.id, id).await?,
        None => None,
    };
    let answer = event_id.and_then(|id| state.ledger.answer_for(project.id, id));

    let slug = project.slug.as_str();
    let mut checks = Vec::new();
    if let Some(id) = event_id {
        checks.push(check_event(id, located.as_ref(), event_job.as_ref(), answer.as_ref(), &rejections, slug));
    }
    checks.push(check_auth(&rejections, slug));
    checks.push(check_arrival(&arrival, &scope, from, to));
    checks.push(check_rejections(&rejections, slug));
    checks.push(check_drops(&drops, &settings, slug));
    checks.push(check_duplicates(&rejections));
    checks.push(check_processing(&lanes, &all_lanes));
    checks.push(check_dead_letters(&dead, from, slug));
    if let Some(l) = &located {
        checks.push(check_issue(l, &arrival));
    }
    checks.push(check_build_identity(&arrival));
    checks.push(check_flood(&floods, &flood_caps, slug));
    checks.push(check_symbolication(&symbolication, &reports));
    checks.push(check_artifact_storage(&storage, &artifact_quota, from));
    checks.push(match scope.platform.as_deref() {
        Some(pl @ ("ios" | "android")) => match check_client_trace_link(&traces, pl, &health) {
            ClientTrace::Judged(c) => c,
            ClientTrace::NotApplicable(why) | ClientTrace::Unknown(why) => {
                Check::new("trace_link", "client → backend trace", Status::Unknown, why, traces.clone())
            }
        },
        _ => check_trace_link(&traces),
    });
    checks.push(check_sdk_health(&health));
    checks.push(check_clock(&arrival));

    let first = |s: Status| checks.iter().find(|c| c.status == s);
    let (status, summary) = match (first(Status::Fail), first(Status::Warn)) {
        (Some(c), _) => ("problems", format!("{}: {}", c.title, c.cause.clone().unwrap_or_else(|| c.summary.clone()))),
        (None, Some(c)) => ("warnings", format!("{}: {}", c.title, c.cause.clone().unwrap_or_else(|| c.summary.clone()))),
        _ if arrival["total"].as_i64() == Some(0) && located.is_none() => ("no_data", "nothing arrived in the window".to_string()),
        _ => ("ok", "everything that reached the server in the window was stored and processed".to_string()),
    };
    let data = json!({
        "schema": DIAGNOSIS_SCHEMA, "schema_version": DIAGNOSIS_VERSION,
        "project": slug,
        "scope": { "from": from, "to": to, "time_basis": "server received_at", "event_id": event_id, "release": scope.release,
                   "platform": scope.platform, "environment": scope.environment, "session_id": session_id },
        "verdict": { "status": status, "summary": summary,
                     "failed": checks.iter().filter(|c| c.status == Status::Fail).map(|c| c.id).collect::<Vec<_>>(),
                     "warnings": checks.iter().filter(|c| c.status == Status::Warn).map(|c| c.id).collect::<Vec<_>>(),
                     "unknown": checks.iter().filter(|c| c.status == Status::Unknown).map(|c| c.id).collect::<Vec<_>>() },
        "checks": checks,
    });
    let mut env = Envelope::new(data);
    if let Some(id) = event_id {
        env.evidence_refs.push(format!("event:{id}"));
    }
    if let Some(issue) = located.as_ref().and_then(|l| l["issue"]["id"].as_str()) {
        env.evidence_refs.push(format!("issue:{issue}"));
    }
    env.coverage = json!({
        "ingest_answers": "counted per project for every refused request whose credential names the project, every refused / duplicate event, and quota / sampling drops; a request whose key never existed names no project and is not counted",
        "event_answers": format!("the newest {} non-accepted per-event answers of THIS server process", ledger::RECENT_CAPACITY),
        "lag_threshold_seconds": LAG_THRESHOLD_SECS, "clock_skew_threshold_seconds": SKEW_THRESHOLD_SECS,
        "artifacts": "the artifact diagnosis report (GET …/events/{id}/symbolication) of at most 3 events: the one asked about and the newest of each unresolved group",
        "not_visible_from_the_server": ["a wrong DSN host", "a DSN missing at runtime", "CSP / CORS blocks in the browser", "events still queued on a device", "an SDK that never initialised"],
    });
    env.warnings.push("The server sees only what reached it. A request that never arrived (wrong host, CSP / CORS, no DSN, SDK not initialised) leaves no trace here: run `argus-build doctor` in the app for that side.".into());
    env.warnings.extend(flush_warning);
    Ok(env)
}

/* ------------------------------------------------------------------------------------ checks */

fn check_event(id: Uuid, located: Option<&Value>, job: Option<&Value>, answer: Option<&ledger::RecentAnswer>, rejections: &[Value], project: &str) -> Check {
    const T: &str = "the event";
    let Some(l) = located else {
        // Not stored: did this server refuse it?
        let refused = answer.map(|a| (a.reason.clone(), a.detail.clone(), a.at)).or_else(|| {
            rejections.iter().find(|r| r["last_event_id"].as_str() == Some(&id.to_string())).map(|r| {
                (
                    r["reason"].as_str().unwrap_or("unknown").to_string(),
                    r["last_detail"].as_str().map(str::to_string),
                    r["last_at"].as_str().and_then(|t| t.parse().ok()).unwrap_or_else(Utc::now),
                )
            })
        });
        return match refused {
            Some((reason, detail, at)) => {
                let (cause, fix) = reason_fix(&reason, detail.as_deref(), project);
                Check::new("event", T, Status::Fail, format!("event {id} was refused by ingest at {}: {reason}", at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)), json!({ "event_id": id, "answer": reason, "detail": detail, "at": at }))
                    .because(cause, fix)
            }
            None => Check::new("event", T, Status::Fail, format!("event {id} never reached this project"), json!({ "event_id": id, "stored": false }))
                .because(
                    "the server has no record of this event id: it was not sent yet (still in the device's queue, offline, or the app was closed before the send), was dropped by the SDK itself (see sdk_health: before_send, overflow, sampling), was sent to another project / server (DSN), or was refused before this server process started",
                    "run `argus-build doctor` against the app (DSN, network path, SDK state); in the app, `getDiagnostics()` shows the queue and the last delivery failure",
                ),
        };
    };
    let error = &l["error"];
    if error.is_null() {
        let tl = &l["timeline"];
        let what = if tl.is_null() {
            "its timeline row is past retention".to_string()
        } else {
            format!("a `{}` event{}", tl["kind"].as_str().unwrap_or("?"), tl["name"].as_str().map(|n| format!(" named {n}")).unwrap_or_default())
        };
        let mut c = Check::new(
            "event",
            T,
            Status::Pass,
            format!("event {id} was stored ({what}); first received {}", l["first_received_at"].as_str().unwrap_or("?")),
            l.clone(),
        );
        if !tl.is_null() && tl["kind"] != "error" && tl["kind"] != "crash" {
            c.status = Status::Warn;
            c = c.because(
                "only error and crash events make issues; this one is on the session timeline (and in traces / flows) only",
                "report failures with captureException / captureMessage (or let the global handlers catch them); `track` and spans never open an issue",
            );
        }
        return c;
    }
    if error["processed_at"].is_null() {
        let (status, cause, fix) = match job {
            Some(j) if j["state"] == "dead" => (
                Status::Fail,
                format!("its processing job is dead-lettered after {} attempts: {}", j["attempts"], j["last_error"].as_str().unwrap_or("no error recorded")),
                format!(
                    "fix the cause, then re-run it: `argus jobs rerun {}` (operator) or POST /api/v1/projects/{project}/jobs/{}/rerun (admin key)",
                    j["id"], j["id"]
                ),
            ),
            Some(j) if j["state"] == "running" => {
                (Status::Warn, "a worker is processing it right now".to_string(), "wait a few seconds and ask again".to_string())
            }
            Some(j) => (
                Status::Fail,
                format!(
                    "it is stored and waiting in the {} lane for {}{}",
                    j["lane"].as_str().unwrap_or("?"),
                    ago(j["waiting_seconds"].as_f64().unwrap_or(0.0)),
                    j["last_error"].as_str().map(|e| format!("; the last attempt failed: {e}")).unwrap_or_default()
                ),
                format!(
                    "make sure `argus worker` (or `argus all`) runs against this database; see `processing` for the lane's backlog ({} sizes it)",
                    lane_env(j["lane"].as_str().unwrap_or(""))
                ),
            ),
            None => (Status::Fail, "it is stored but neither processed nor queued".to_string(), format!("reprocess it: `argus reprocess --project {project}`")),
        };
        return Check::new("event", T, status, format!("event {id} is stored but not processed"), json!({ "event": l, "job": job })).because(cause, fix);
    }
    let issue = &l["issue"];
    let mut c = Check::new(
        "event",
        T,
        Status::Pass,
        format!(
            "event {id} was stored and processed{} (symbolication {})",
            issue["short_id"]
                .as_i64()
                .map(|n| format!(" into issue #{n} \"{}\" ({})", issue["title"].as_str().unwrap_or(""), issue["state"].as_str().unwrap_or("?")))
                .unwrap_or_default(),
            error["symbolication_status"].as_str().unwrap_or("?")
        ),
        l.clone(),
    );
    if issue.is_null() {
        c.status = Status::Warn;
        c = c.because("the event was processed but belongs to no issue", "see `argus event` for the derived state; reprocess the project if it persists");
    }
    c
}

fn sum_class(rejections: &[Value], class: &str) -> i64 {
    rejections.iter().filter(|r| r["class"] == class).map(|r| r["count"].as_i64().unwrap_or(0)).sum()
}

fn check_auth(rejections: &[Value], project: &str) -> Check {
    const T: &str = "ingest credential";
    let auth: Vec<&Value> = rejections.iter().filter(|r| r["class"] == "auth").collect();
    let Some(top) = auth.first() else {
        return Check::new(
            "ingest_auth",
            T,
            Status::Pass,
            "no request with a revoked key or a key of another kind of this project reached ingest",
            json!({ "refused": 0 }),
        );
    };
    let reason = top["reason"].as_str().unwrap_or("unknown");
    let (cause, fix) = reason_fix(reason, top["last_detail"].as_str(), project);
    Check::new(
        "ingest_auth",
        T,
        Status::Fail,
        format!("{} request(s) refused: {reason}, last at {}", sum_class(rejections, "auth"), top["last_at"].as_str().unwrap_or("?")),
        json!({ "refused": auth }),
    )
    .because(cause, fix)
}

fn check_arrival(a: &Value, scope: &Scope, from: DateTime<Utc>, to: DateTime<Utc>) -> Check {
    const T: &str = "arrival";
    let total = a["total"].as_i64().unwrap_or(0);
    let filters: Vec<String> = [("release", &scope.release), ("platform", &scope.platform), ("environment", &scope.environment)]
        .iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k} {v}")))
        .chain(scope.session_id.map(|s| format!("session {s}")))
        .collect();
    let what = if filters.is_empty() { "this project".to_string() } else { filters.join(", ") };
    if total == 0 {
        return Check::new("arrival", T, Status::Fail, format!("nothing from {what} arrived between {} and {}", from.format("%H:%M"), to.format("%H:%M UTC")), a.clone()).because(
            "no event of this scope reached the project in the window (server receive time)",
            "run `argus-build doctor` in the app: it checks the DSN the app really uses, that the SDK initialised, and the network path (host, CORS, CSP); a release / platform filter must match exactly what the SDK sends",
        );
    }
    let errors: i64 = ["error", "crash"].iter().map(|k| a["by_kind"][k].as_i64().unwrap_or(0)).sum();
    Check::new(
        "arrival",
        T,
        Status::Pass,
        format!(
            "{total} event(s) from {what}, {errors} error / crash; platforms {}; last received {}",
            a["platforms"].as_array().map(|p| p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
            a["last_received_at"].as_str().unwrap_or("?")
        ),
        a.clone(),
    )
}

fn check_rejections(rejections: &[Value], project: &str) -> Check {
    const T: &str = "ingest refusals";
    let refused: Vec<&Value> = rejections.iter().filter(|r| r["class"] == "event" || r["class"] == "request").collect();
    let Some(top) = refused.first() else {
        return Check::new("ingest_rejections", T, Status::Pass, "ingest refused no request and no event of this project", json!({ "refused": [] }));
    };
    let reason = top["reason"].as_str().unwrap_or("unknown");
    let (cause, fix) = reason_fix(reason, top["last_detail"].as_str(), project);
    let n: i64 = refused.iter().map(|r| r["count"].as_i64().unwrap_or(0)).sum();
    // Retried by the SDK: an outage, not a loss.
    let transient = refused.iter().all(|r| matches!(r["reason"].as_str(), Some("throttled" | "backpressure" | "storage_unavailable")));
    Check::new(
        "ingest_rejections",
        T,
        if transient { Status::Warn } else { Status::Fail },
        format!("{n} refused, most often `{reason}` ({}×; last: {})", top["count"], top["last_detail"].as_str().unwrap_or("no detail")),
        json!({ "refused": refused }),
    )
    .because(cause, fix)
}

fn check_drops(drops: &Value, settings: &Value, project: &str) -> Check {
    const T: &str = "quota and sampling";
    let total = drops["total"].as_i64().unwrap_or(0);
    let evidence = json!({ "drops": drops, "settings": settings });
    if total == 0 {
        return Check::new("ingest_drops", T, Status::Pass, "ingest dropped nothing by quota or sampling", evidence);
    }
    let by_kind = drops["by_kind"].as_array().cloned().unwrap_or_default();
    let quota_errors: i64 = by_kind.iter().filter(|r| r["reason"] == "quota_exceeded" && r["kind"] == "error").map(|r| r["count"].as_i64().unwrap_or(0)).sum();
    let quota: i64 = drops["by_reason"]["quota_exceeded"].as_i64().unwrap_or(0);
    let sampled: i64 = drops["by_reason"]["sampled"].as_i64().unwrap_or(0);
    let budget: i64 = drops["by_reason"]["budget"].as_i64().unwrap_or(0);
    let top = by_kind.first().cloned().unwrap_or(Value::Null);
    let reason = if quota > 0 {
        "quota_exceeded"
    } else if budget > 0 {
        "budget"
    } else {
        "sampled"
    };
    let detail = match reason {
        "budget" => {
            let kinds: Vec<&str> = by_kind.iter().filter(|r| r["reason"] == "budget").filter_map(|r| r["kind"].as_str()).collect();
            format!("{budget} timeline event(s) dropped by the event budget {}, kinds {}", settings["event_budget"], kinds.join(", "))
        }
        "quota_exceeded" if quota_errors > 0 => format!("{quota_errors} error event(s) over max_errors_per_minute = {}", settings["max_errors_per_minute"]),
        "quota_exceeded" => format!("{quota} telemetry event(s) over the project's per-minute limits, most of kind {}", top["kind"].as_str().unwrap_or("?")),
        _ => {
            let kind = by_kind.iter().find(|r| r["reason"] == "sampled").and_then(|r| r["kind"].as_str()).unwrap_or("?");
            format!("{sampled} {kind} event(s) outside sample_rates.{kind} = {}", settings["sample_rates"][kind])
        }
    };
    let (cause, fix) = reason_fix(reason, Some(&detail), project);
    Check::new(
        "ingest_drops",
        T,
        if quota_errors > 0 { Status::Fail } else { Status::Warn },
        format!(
            "{total} event(s) dropped ({quota} quota_exceeded, {sampled} sampled, {budget} budget); last at {}",
            drops["last_drop_at"].as_str().unwrap_or("?")
        ),
        evidence,
    )
    .because(cause, fix)
}

fn check_flood(windows: &[Value], caps: &argus_domain::flood::FloodCaps, project: &str) -> Check {
    const T: &str = "flood caps";
    let evidence = json!({ "caps": caps, "hours": windows });
    if windows.is_empty() {
        return Check::new(
            "flood",
            T,
            Status::Pass,
            format!(
                "no flood cap held anything (per hour: {} new issues, {} alerts per project; {} / {} per subject)",
                caps.new_issues_per_hour, caps.alerts_per_hour, caps.subject_new_issues_per_hour, caps.subject_alerts_per_hour
            ),
            evidence,
        );
    }
    let held: i64 = windows.iter().map(|w| w["events_held"].as_i64().unwrap_or(0)).sum();
    let alerts: i64 = windows.iter().map(|w| w["alerts_held"].as_i64().unwrap_or(0)).sum();
    let newest = &windows[0];
    let cap = newest["flood_alert"]["cap"].as_str().unwrap_or("a cap");
    let top = newest["flood_alert"]["top_subject"].as_str().map_or_else(String::new, |s| format!("; most new issues came from subject {s}"));
    Check::new(
        "flood",
        T,
        Status::Warn,
        format!("{} hour(s) hit a flood cap: {held} error(s) stored without opening an issue, {alerts} alert(s) not sent", windows.len()),
        evidence,
    )
    .because(
        format!("{cap} was reached in the hour from {} UTC{top}", newest["window_start"].as_str().unwrap_or("?")),
        format!(
            "Open the held errors from GET /api/v1/projects/{project}/stats/flood (each has a sample event id); they join their issue when their fingerprint returns in an hour with room. A flood from a public key: rotate the ingest key (`argus keys rotate`). A real incident: raise the caps (PUT …/settings/ingest `flood`)."
        ),
    )
}

fn check_artifact_storage(u: &argus_storage_postgres::artifacts::StorageUsage, q: &argus_domain::artifact_quota::ArtifactQuota, from: DateTime<Utc>) -> Check {
    const T: &str = "artifact storage";
    let share = if q.quota_bytes > 0 { u.used_bytes as f64 / q.quota_bytes as f64 } else { 0.0 };
    let mib = |b: i64| b as f64 / (1u64 << 20) as f64;
    let evidence = json!({ "usage": u, "quota_bytes": q.quota_bytes, "protect_active_days": q.protect_active_days, "used_share": share });
    let summary = format!(
        "artifacts take {:.1} of {:.0} MiB ({:.0} %), {} build(s) stored, {} evicted",
        mib(u.used_bytes),
        mib(q.quota_bytes as i64),
        share * 100.0,
        u.builds,
        u.evicted_builds
    );
    let evicted_now = u.last_eviction_at.is_some_and(|t| t >= from);
    if share < argus_domain::artifact_quota::WARN_AT_SHARE && !evicted_now {
        return Check::new("artifact_storage", T, Status::Pass, summary, evidence);
    }
    Check::new("artifact_storage", T, Status::Warn, summary, evidence).because(
        if evicted_now { "the quota evicted builds in this window: their events show \"artifact missing\" (evicted by quota)" } else { "the quota is nearly full: the next uploads evict the oldest builds" },
        "Raise artifact_storage.quota_bytes (PUT …/settings/ingest), or upload less: emulator ABIs are left out by default, unchanged files are stored once. An evicted build comes back by uploading it again.",
    )
}

fn check_duplicates(rejections: &[Value]) -> Check {
    const T: &str = "duplicates";
    let n = sum_class(rejections, "duplicate");
    if n == 0 {
        return Check::new("duplicates", T, Status::Pass, "no event was answered `duplicate`", json!({ "duplicates": 0 }));
    }
    let r = rejections.iter().find(|r| r["class"] == "duplicate").cloned().unwrap_or(Value::Null);
    Check::new(
        "duplicates",
        T,
        Status::Pass,
        format!("{n} event(s) answered `duplicate`: already stored, counted once (newest {})", r["last_event_id"].as_str().unwrap_or("?")),
        json!({ "duplicates": n, "newest": r }),
    )
}

fn check_processing(lanes: &[Value], all: &[argus_storage_postgres::jobs::LaneStats]) -> Check {
    const T: &str = "processing (worker)";
    // This project's lanes only. The installation's counts (every tenant's jobs) decide the cause
    // below — no worker at all, none for this lane, or behind — but are not shown: they would tell
    // every project's key how busy the other tenants are (G17).
    let evidence = json!({ "project_lanes": lanes });
    let lagging: Vec<&Value> =
        lanes.iter().filter(|l| l["due"].as_i64().unwrap_or(0) > 0 && l["oldest_due_age_seconds"].as_f64().unwrap_or(0.0) > LAG_THRESHOLD_SECS).collect();
    let Some(worst) = lagging
        .iter()
        .max_by(|a, b| a["oldest_due_age_seconds"].as_f64().partial_cmp(&b["oldest_due_age_seconds"].as_f64()).unwrap_or(std::cmp::Ordering::Equal))
    else {
        let queued: i64 = lanes.iter().map(|l| l["queued"].as_i64().unwrap_or(0)).sum();
        return Check::new(
            "processing",
            T,
            Status::Pass,
            format!("no job of this project waits longer than {LAG_THRESHOLD_SECS:.0} s ({queued} queued)"),
            evidence,
        );
    };
    let lane = worst["lane"].as_str().unwrap_or("?");
    let running: i64 = all.iter().map(|l| l.running).sum();
    let lane_running = all.iter().find(|l| l.lane.as_str() == lane).map_or(0, |l| l.running);
    let summary = format!(
        "events are accepted but the {lane} lane has {} job(s) due, the oldest waiting {}",
        worst["due"],
        ago(worst["oldest_due_age_seconds"].as_f64().unwrap_or(0.0))
    );
    let (cause, fix) = if running == 0 {
        (
            "no worker is processing jobs: none is running anywhere in the installation".to_string(),
            "start the worker: `argus worker` (or `argus all`) with the same ARGUS_DATABASE_URL as the server; `argus jobs stats` shows the queue".to_string(),
        )
    } else if lane_running == 0 {
        (
            format!("workers run, but none takes {lane} jobs (its slots are 0, or a worker for this lane is down)"),
            format!("give the lane slots: {} ≥ 1 on a running worker", lane_env(lane)),
        )
    } else {
        (
            format!("the workers are behind on the {lane} lane"),
            format!("add slots ({}) or worker processes; `argus jobs stats` shows each lane", lane_env(lane)),
        )
    };
    let mut cause = cause;
    if let Some(e) = worst["last_error"].as_str() {
        cause.push_str(&format!("; jobs are also retrying after failures (last: {e})"));
    }
    Check::new("processing", T, Status::Fail, summary, evidence).because(cause, fix)
}

fn check_dead_letters(dead: &[argus_storage_postgres::jobs::DeadJob], from: DateTime<Utc>, project: &str) -> Check {
    const T: &str = "dead letters";
    let recent: Vec<&argus_storage_postgres::jobs::DeadJob> = dead.iter().filter(|j| j.dead_at.unwrap_or(j.created_at) >= from).collect();
    let evidence = json!({ "in_window": recent.len(), "retained": dead.len(), "newest": dead.iter().take(5).collect::<Vec<_>>() });
    let Some(j) = recent.first() else {
        let mut c = Check::new("dead_letters", T, Status::Pass, "no job of this project was dead-lettered in the window", evidence);
        if !dead.is_empty() {
            c.summary = format!("no job died in the window ({} older dead job(s) are retained)", dead.len());
        }
        return c;
    };
    Check::new(
        "dead_letters",
        T,
        Status::Fail,
        format!("{} job(s) dead-lettered in the window; newest: {} ({} lane) after {} attempts", recent.len(), j.kind, j.lane.as_str(), j.attempts),
        evidence,
    )
    .because(
        format!("the job failed every attempt: {}", j.last_error.as_deref().unwrap_or("no error recorded")),
        format!(
            "fix the cause, then re-run: `argus jobs rerun {}` (operator) or POST /api/v1/projects/{project}/jobs/{}/rerun (admin key); re-running is safe",
            j.id, j.id
        ),
    )
}

fn check_issue(l: &Value, arrival: &Value) -> Check {
    const T: &str = "issue visibility";
    let issue = &l["issue"];
    if issue.is_null() {
        return Check::new("issue_visibility", T, Status::Unknown, "the event has no issue (not an error, or not processed yet)", Value::Null);
    }
    let n = issue["short_id"].as_i64().unwrap_or(0);
    let state = issue["state"].as_str().unwrap_or("?");
    let evidence = json!({ "issue": issue, "event": l["error"] });
    if !issue["merged_into"].is_null() {
        return Check::new("issue_visibility", T, Status::Warn, format!("issue #{n} was merged into another issue"), evidence).because(
            "its occurrences are listed under the issue it was merged into",
            format!("open issue {} (the old URL redirects there)", issue["merged_into"].as_str().unwrap_or("?")),
        );
    }
    if state != "resolved" {
        return Check::new(
            "issue_visibility",
            T,
            Status::Pass,
            format!("issue #{n} is {state}: listed in the default view (All, and the {state} tab)"),
            evidence,
        );
    }
    let occurred: Option<DateTime<Utc>> = l["error"]["occurred_at"].as_str().and_then(|t| t.parse().ok());
    let resolved: Option<DateTime<Utc>> = issue["resolved_at"].as_str().and_then(|t| t.parse().ok());
    let skew = arrival["clock_offsets"].as_array().and_then(|o| o.first()).and_then(|o| o["offset_seconds"].as_f64()).filter(|s| s.abs() > SKEW_THRESHOLD_SECS);
    let why = match (occurred, resolved) {
        (Some(o), Some(r)) if o <= r => format!(
            "this occurrence's client time ({}) is before the resolution ({}), so it did not regress the issue{}",
            o.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            r.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            skew.map(|s| format!(" — a client clock {} {} the server explains it", ago(s), if s < 0.0 { "behind" } else { "ahead of" })).unwrap_or_default()
        ),
        _ => format!(
            "the occurrence comes from a release older than the fix ({}): a late upload from an old build is not a regression",
            issue["resolved_in_release"].as_str().unwrap_or("?")
        ),
    };
    Check::new(
        "issue_visibility",
        T,
        Status::Warn,
        format!("issue #{n} \"{}\" is resolved: hidden from the New / Regressed tabs", issue["title"].as_str().unwrap_or("")),
        evidence,
    )
    .because(why, "find it under the Resolved tab (or `?state=resolved`); if the error is really back, set the issue to new")
}

fn check_build_identity(a: &Value) -> Check {
    const T: &str = "release / build identity";
    let errors: i64 = ["error", "crash"].iter().map(|k| a["by_kind"][k].as_i64().unwrap_or(0)).sum();
    if errors == 0 {
        return Check::new("build_identity", T, Status::Unknown, "no error in the window to look at", json!({ "releases": a["releases"] }));
    }
    let without = a["without_release"].as_i64().unwrap_or(0);
    if without > 0 {
        return Check::new(
            "build_identity",
            T,
            Status::Warn,
            format!("{without} of {errors} error(s) carry no release"),
            json!({ "releases": a["releases"], "without_release": without }),
        )
        .because(
            "without a release an error cannot be matched to regressions, fix verification or commits",
            "set ARGUS_RELEASE where the app runs (or pass `release` to init); mobile: the app version and build come from the native module",
        );
    }
    Check::new(
        "build_identity",
        T,
        Status::Pass,
        format!(
            "every error carries a release ({})",
            a["releases"].as_array().map(|r| r.iter().filter_map(Value::as_str).take(3).collect::<Vec<_>>().join(", ")).unwrap_or_default()
        ),
        json!({ "releases": a["releases"] }),
    )
}

fn check_symbolication(s: &Value, reports: &[Value]) -> Check {
    const T: &str = "symbolication";
    let by = &s["by_status"];
    let total: i64 = by.as_object().map(|o| o.values().filter_map(Value::as_i64).sum()).unwrap_or(0);
    // Unresolved groups whose newest event has nothing to symbolicate (a Node process running its
    // source: `artifacts_not_applicable` in its report) are not a gap. A group without a report
    // (more than 3 unresolved groups) stays unresolved.
    let not_applicable: i64 = s["unresolved"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| reports.iter().any(|r| r["event_id"] == u["example_event_id"] && !r["artifacts_not_applicable"].is_null()))
        .map(|u| u["events"].as_i64().unwrap_or(0))
        .sum();
    let evidence = json!({ "by_status": by, "unresolved": s["unresolved"], "not_applicable": not_applicable, "reports": reports });
    // The first lookup any report could not resolve: the identity looked for, the reason, the fix.
    let lookup = reports.iter().find_map(|r| r["lookups"].as_array()?.iter().find(|l| l["now"]["reason"] != "resolved").map(|l| (r, l)));
    let unresolved =
        (["missing_artifact", "invalid_artifact", "failed", "partial"].iter().map(|k| by[k].as_i64().unwrap_or(0)).sum::<i64>() - not_applicable).max(0);
    if total == 0 && lookup.is_none() {
        return Check::new("symbolication", T, Status::Unknown, "no error in the window to look at", evidence);
    }
    let Some((report, l)) = lookup else {
        if unresolved > 0 {
            return Check::new("symbolication", T, Status::Warn, format!("{unresolved} of {total} error(s) unresolved ({by})"), evidence).because(
                "the artifact diagnosis found no unresolved lookup for the examined events (the artifacts may have arrived since)",
                "open GET …/events/{id}/symbolication for one of them; an artifact uploaded later re-resolves waiting events",
            );
        }
        let pending = by["pending"].as_i64().unwrap_or(0);
        let mut summary =
            if pending > 0 { format!("{total} error(s), {pending} not processed yet (see processing)") } else { format!("{total} error(s): {by}") };
        if not_applicable > 0 {
            summary.push_str(&format!(
                "; {not_applicable} from a Node process running its source files (no bundle, no compiled output): nothing to symbolicate, the frames are shown as reported"
            ));
        }
        return Check::new("symbolication", T, Status::Pass, summary, evidence);
    };
    let id = &l["identity"];
    let what = match id["type"].as_str() {
        Some("js_map") => {
            format!("the source map of {} in artifact set `{}`", id["file"].as_str().unwrap_or("?"), id["artifact_set_id"].as_str().unwrap_or("?"))
        }
        Some("r8_mapping") => format!("the R8 mapping of artifact set `{}`", id["artifact_set_id"].as_str().unwrap_or("?")),
        Some("macho_uuid") | Some("debug_id") => {
            format!("the debug symbols of {} ({})", id["image"].as_str().unwrap_or("an image"), id["debug_id"].as_str().unwrap_or("?"))
        }
        _ => "an artifact set id".to_string(),
    };
    let reason = l["now"]["reason"].as_str().unwrap_or("?");
    let cause = format!(
        "event {} looked for {what}: {reason}{}",
        report["event_id"].as_str().unwrap_or("?"),
        l["now"]["explanation"].as_str().map(|e| format!(" — {e}")).unwrap_or_default()
    );
    let fix = l["fix"].as_str().map(str::to_string).unwrap_or_else(|| "upload the build's artifacts under the identity the event names".into());
    Check::new("symbolication", T, Status::Fail, format!("{} of {total} error(s) unresolved ({by}); first reason: {reason}", unresolved.max(1)), evidence)
        .because(cause, fix)
}

/// The client side of the trace, by the platforms seen: a browser (`web`), a mobile app (`ios` /
/// `android`), or both. Evidence without the platform lists (an older store) reads as a browser.
fn trace_client(t: &Value) -> &'static str {
    let seen: Vec<&str> = t["client_platforms"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(t["requests"]["platforms"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    let mobile = seen.iter().any(|p| *p == "ios" || *p == "android");
    match (seen.contains(&"web"), mobile) {
        (false, true) => "app",
        (true, true) => "browser / app",
        _ => "browser",
    }
}

pub(crate) fn check_trace_link(t: &Value) -> Check {
    const T: &str = "client → backend trace";
    let client = trace_client(t);
    let errors = t["client_errors"].as_i64().or(t["web_errors"].as_i64()).unwrap_or(0);
    // Client errors tied to a request first; else the failed client requests that sent `traceparent`.
    let (what, examined, joined) = match t["examined"].as_i64().unwrap_or(0) {
        0 => (
            format!("failed {client} request(s) with a trace"),
            t["requests"]["examined"].as_i64().unwrap_or(0),
            t["requests"]["joined_server"].as_i64().unwrap_or(0),
        ),
        n => (format!("traced {client} error(s)"), n, t["joined_server"].as_i64().unwrap_or(0)),
    };
    if examined == 0 {
        if errors > 0 {
            return Check::new(
                "trace_link",
                T,
                Status::Warn,
                format!("{errors} {client} error(s), none tied to a request, and no {client} request with a trace"),
                t.clone(),
            )
            .because(
                format!("the {client} errors carry no trace id: they were not raised from a request the SDK saw"),
                "throw with `{ cause: response }` or call linkErrorToResponse(err, res) where a failed response becomes an error",
            );
        }
        return Check::new("trace_link", T, Status::Unknown, "no browser or app error or request with a trace in the window", t.clone());
    }
    if joined == examined {
        return Check::new("trace_link", T, Status::Pass, format!("all {examined} {what} joined a server trace"), t.clone());
    }
    let summary = format!("{} of {examined} {what} have no server span in their trace", examined - joined);
    let (cause, fix) = if t["server_events_in_window"].as_i64() == Some(0) {
        (
            "no server runtime of this project sent anything in the window: the backend SDK is not initialised, or sends to another project".to_string(),
            "run `argus-build discover` (next:server must be connected) and check ARGUS_DSN where the server runs".to_string(),
        )
    } else if t["server_requests_with_inbound_trace"].as_i64() == Some(0) {
        // A browser sends `traceparent` to its own origin by default; an app has no origin, so only
        // to the hosts in tracePropagationTargets (requests to others are `trace_propagated: false`).
        let browser = "same-origin requests carry it by default; for an API on another origin list it in tracePropagationTargets (and allow the `traceparent` header in that API's CORS)";
        let app =
            "an app sends it only to the hosts in tracePropagationTargets: list the API's host there (init option of @getargus/react-native / @getargus/expo)";
        let how = match client {
            "browser" => browser.to_string(),
            "app" => app.to_string(),
            _ => format!("{browser}; {app}"),
        };
        (
            format!("the server handled requests but none continued a {client} trace: the `traceparent` header did not reach it"),
            format!("{how}; a proxy / CDN that strips request headers must pass `traceparent`"),
        )
    } else {
        (
            format!("server spans exist, but under other trace ids than the {client}'s"),
            "the request is not the one the server instrumented (another route or service), or a proxy replaced `traceparent` for some requests; see the example trace".to_string(),
        )
    };
    Check::new("trace_link", T, if joined == 0 { Status::Fail } else { Status::Warn }, summary, t.clone()).because(cause, fix)
}

/// The trace link of one mobile app (`ios` / `android`), which sends `traceparent` only to the
/// hosts in its `tracePropagationTargets`. A browser propagates to its own origin by default, so
/// it is judged by [`check_trace_link`] alone.
#[derive(Debug, Clone)]
pub(crate) enum ClientTrace {
    /// Its requests did send `traceparent`: judged like a browser's, on its own errors and requests.
    Judged(Check),
    /// The SDK says it propagates to no host, and no request of it did: there is no link to make.
    NotApplicable(String),
    /// Nothing shows propagation yet, and the SDK does not say it is off (an older SDK).
    Unknown(String),
}

/// `trace_propagation` of the newest health reports: `off` / `targets`, `None` when no report names it.
pub(crate) fn reported_propagation(health: &[Value]) -> Option<&str> {
    let said: Vec<&str> = health.iter().filter_map(|r| r["attributes"]["capabilities"]["trace_propagation"].as_str()).collect();
    if said.contains(&"targets") { Some("targets") } else { said.first().copied() }
}

/// Judges the trace link of a mobile app from the evidence of its own platform (`trace_links`,
/// `by_platform`): an error made from a request whose ids never left the device, or an app whose
/// requests never sent `traceparent`, is no broken link. One request that did send it makes the
/// link expected, and then a request or error that does not join is a failure as before.
pub(crate) fn check_client_trace_link(t: &Value, platform: &str, health: &[Value]) -> ClientTrace {
    let b = &t["by_platform"][platform];
    if !b.is_object() && t["by_platform"].is_null() {
        // Evidence of a storage layer without the split: judged as a whole, as before.
        return ClientTrace::Judged(check_trace_link(t));
    }
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let requests = &t["requests"]["by_platform"][platform];
    // Evidence of propagation: a request that sent `traceparent`, or an error whose trace the backend continued.
    let propagated = n(&b["requests_propagated"]) > 0 || n(&requests["examined"]) > 0 || n(&b["joined_server"]) > 0;
    let unpropagated = n(&b["unpropagated_errors"]);
    let off = reported_propagation(health) == Some("off");
    if propagated {
        let own = json!({
            "web_errors": 0,
            "client_errors": n(&b["errors"]) - unpropagated,
            "client_platforms": [platform],
            "examined": n(&b["examined"]),
            "joined_server": n(&b["joined_server"]),
            "server_events_in_window": t["server_events_in_window"],
            "server_requests_with_inbound_trace": t["server_requests_with_inbound_trace"],
            "requests": { "examined": n(&requests["examined"]), "joined_server": n(&requests["joined_server"]), "platforms": [platform] },
        });
        return ClientTrace::Judged(check_trace_link(&own));
    }
    let from_requests = match unpropagated {
        0 => String::new(),
        k => format!(" ({k} of its errors came from requests that did not send it)"),
    };
    if off {
        ClientTrace::NotApplicable(format!(
            "This app does not propagate traces (its `tracePropagationTargets` is empty), so there is nothing to join{from_requests}."
        ))
    } else {
        ClientTrace::Unknown(format!(
            "No request of this app has sent `traceparent` yet{from_requests}: an app sends it only to the hosts in `tracePropagationTargets`, and this SDK does not say whether that list is empty."
        ))
    }
}

/// What one health report says is wrong: (code, cause, fix, is_failure).
pub(crate) fn health_problems(r: &Value) -> Vec<(String, String, String, bool)> {
    let a = &r["attributes"];
    let caps = &a["capabilities"];
    let platform = r["platform"].as_str().unwrap_or("");
    let mobile = platform == "ios" || platform == "android";
    let mut out = Vec::new();
    if caps["native_module"].as_bool() == Some(false) && mobile {
        out.push((
            "native_module_absent".into(),
            "the app runs without the Argus native module: native crashes, the app / build identity from the binary and the durable native queue are missing"
                .into(),
            "install @getargus/expo and rebuild the binary (expo prebuild / eas build, or `pod install` + a native build); Expo Go cannot load it".into(),
            true,
        ));
    }
    if caps["durable_spool"].as_bool() == Some(false) {
        out.push((
            "queue_not_durable".into(),
            format!(
                "the SDK's queue is in memory ({}): events waiting while offline are lost when the app is killed",
                a["storage"].as_str().unwrap_or("memory")
            ),
            if mobile {
                "install expo-sqlite or react-native-mmkv (or build with the native module), and keep `persist` on".into()
            } else {
                "keep `persist` on; in a browser IndexedDB was unavailable (private mode / blocked storage)".into()
            },
            false,
        ));
    }
    if let Some(n) = caps["init_count"].as_i64().filter(|n| *n > 1) {
        out.push((
            "initialised_twice".into(),
            format!("init() ran {n} times in one runtime: each call replaces the previous client (and its options), so the last one wins"),
            "call init once, at the entry point (`argus-build discover` lists the init sites)".into(),
            false,
        ));
    }
    if let Some(n) = caps["sdk_copies"].as_i64().filter(|n| *n > 1) {
        out.push((
            "sdk_copies".into(),
            format!("{n} copies of @getargus/core are loaded in one runtime"),
            "deduplicate the dependency (one version of the @getargus packages; check the lockfile)".into(),
            false,
        ));
    }
    if let Some(csp) = caps["csp_blocked"].as_str() {
        out.push((
            "csp_blocked".into(),
            format!("the page's Content-Security-Policy blocked the ingest request ({csp})"),
            "add the Argus origin to connect-src".into(),
            true,
        ));
    }
    if let Some(dropped) = a["dropped"].as_object() {
        let n = |k: &str| dropped.get(k).and_then(Value::as_i64).unwrap_or(0);
        let overflow: i64 = dropped.iter().filter(|(k, _)| k.starts_with("overflow")).map(|(_, v)| v.as_i64().unwrap_or(0)).sum();
        if overflow + n("ttl_expired") > 0 {
            out.push((
                "queue_dropped".into(),
                format!(
                    "the SDK dropped {} event(s) from its queue ({} over capacity, {} expired) — it could not deliver them in time",
                    overflow + n("ttl_expired"),
                    overflow,
                    n("ttl_expired")
                ),
                "look at last_failure: the endpoint was unreachable or refused; offline devices drop the oldest low-priority events first".into(),
                n("overflow_error") + n("overflow_crash") > 0,
            ));
        }
        if n("before_send") > 0 {
            out.push((
                "before_send".into(),
                format!("the app's beforeSend hook dropped {} event(s)", n("before_send")),
                "check beforeSend: returning null drops the event".into(),
                false,
            ));
        }
        let rejected: Vec<String> = dropped.iter().filter(|(k, _)| k.starts_with("rejected:")).map(|(k, v)| format!("{k} {v}")).collect();
        if !rejected.is_empty() {
            out.push((
                "server_rejected".into(),
                format!("the server refused events the SDK sent: {}", rejected.join(", ")),
                "see ingest_rejections / ingest_drops above".into(),
                false,
            ));
        }
        for k in ["spool_error", "too_large", "bad_request"] {
            if n(k) > 0 {
                out.push((k.into(), format!("the SDK dropped {} event(s): {k}", n(k)), "update the SDK; report it if it persists".into(), false));
            }
        }
    }
    if a["circuit"] == "open" || (a["consecutive_failures"].as_i64().unwrap_or(0) > 0 && a["last_failure"].is_string()) {
        out.push((
            "delivery_failing".into(),
            format!(
                "when it reported, delivery was failing: {} ({} in a row)",
                a["last_failure_detail"].as_str().or(a["last_failure"].as_str()).unwrap_or("?"),
                a["consecutive_failures"]
            ),
            "the SDK retries by itself; a persistent auth failure means the DSN's key is wrong or revoked".into(),
            false,
        ));
    }
    if a["sampled"].as_bool() == Some(false) {
        out.push((
            "session_sampled_out".into(),
            format!("the session is outside the SDK's sample (sampleRate {}): its non-error telemetry is held back, errors are still sent", a["sample_rate"]),
            "raise sampleRate in init if every session's telemetry is needed".into(),
            false,
        ));
    }
    out
}

fn check_sdk_health(reports: &[Value]) -> Check {
    const T: &str = "SDK self-report";
    if reports.is_empty() {
        return Check::new("sdk_health", T, Status::Unknown, "no runtime sent an sdk.health report in the window", json!({ "reports": 0 })).because(
            "a runtime reports with the first error of a session and every 5 minutes after a change; one that never delivered anything cannot report",
            "call getDiagnostics() in the app, or run `argus-build doctor` for the SDK's own view",
        );
    }
    let mut problems: Vec<Value> = Vec::new();
    for r in reports {
        for (code, cause, fix, is_fail) in health_problems(r) {
            problems.push(json!({ "runtime_id": r["runtime_id"], "platform": r["platform"], "release": r["release"], "code": code, "cause": cause, "fix": fix, "failure": is_fail }));
        }
    }
    let fail = problems.iter().any(|p| p["failure"] == true);
    // The cause named is the first failure, else the first warning.
    let first = problems
        .iter()
        .find(|p| p["failure"] == true)
        .or(problems.first())
        .map(|p| (p["cause"].as_str().unwrap_or("").to_string(), p["fix"].as_str().unwrap_or("").to_string()));
    let evidence = json!({ "reports": reports.len(), "problems": problems, "newest": reports.iter().take(5).collect::<Vec<_>>() });
    match first {
        None => Check::new("sdk_health", T, Status::Pass, format!("{} runtime(s) reported, none with a problem", reports.len()), evidence),
        Some((cause, fix)) => {
            let codes: Vec<&str> = problems.iter().filter_map(|p| p["code"].as_str()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
            Check::new(
                "sdk_health",
                T,
                if fail { Status::Fail } else { Status::Warn },
                format!("{} runtime(s) reported; problems: {}", reports.len(), codes.join(", ")),
                evidence,
            )
            .because(cause, fix)
        }
    }
}

fn check_clock(a: &Value) -> Check {
    const T: &str = "client clocks";
    let offsets = a["clock_offsets"].as_array().cloned().unwrap_or_default();
    if offsets.is_empty() {
        return Check::new("clock_skew", T, Status::Unknown, "no event with a runtime id in the window", json!({ "clock_offsets": [] }));
    }
    let worst = &offsets[0];
    let s = worst["offset_seconds"].as_f64().unwrap_or(0.0);
    if s.abs() <= SKEW_THRESHOLD_SECS {
        return Check::new("clock_skew", T, Status::Pass, format!("client clocks within {} of the server", ago(s)), json!({ "clock_offsets": offsets }));
    }
    let dir = if s < 0.0 { "behind" } else { "ahead of" };
    Check::new(
        "clock_skew",
        T,
        Status::Warn,
        format!(
            "a {} runtime's clock is {} {dir} the server{}",
            worst["platform"].as_str().unwrap_or("?"),
            ago(s),
            // Even its least-delayed event is that far behind: a wrong clock, or a device that held
            // every event of the window that long (offline) — the two cannot be told apart.
            if s < 0.0 { ", or it held every event it sent in this window at least that long (offline)" } else { "" }
        ),
        json!({ "clock_offsets": offsets }),
    )
    .because(
        format!(
            "views by event time place its events {} {}: session timeline windows, release comparison and occurrence order; an occurrence that looks older than a resolution does not regress the issue, and one older than the dedup window is refused `too_old`. This diagnosis and the issue list use server receive time",
            ago(s),
            if s < 0.0 { "too early" } else { "too late" }
        ),
        "fix the device / server clock (NTP); to find its events use a server-time window (this diagnosis, the issue list) instead of an event-time one",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_a_concrete_fix() {
        for r in [
            "quota_exceeded",
            "sampled",
            "revoked_key:ingest",
            "expired_key:ingest",
            "wrong_key_kind:upload",
            "invalid_schema",
            "too_old",
            "subject_deleted",
            "duplicate",
            "throttled",
            "backpressure",
        ] {
            let (cause, fix) = reason_fix(r, Some("x"), "app");
            assert!(!cause.is_empty() && fix.len() > 20, "{r}: {cause} / {fix}");
            assert!(!fix.contains("docs/protocol/wire-v1.md"), "{r} must not fall through to the generic fix");
        }
        assert!(reason_fix("wrong_key_kind:upload", None, "app").0.contains("upload key"));
    }

    #[test]
    fn health_problems_name_the_mobile_and_init_cases() {
        let r = json!({ "platform": "android", "attributes": { "storage": "memory", "capabilities": { "native_module": false, "durable_spool": false, "init_count": 2 }, "dropped": { "overflow_low": 3 } } });
        let codes: Vec<String> = health_problems(&r).into_iter().map(|p| p.0).collect();
        assert_eq!(codes, ["native_module_absent", "queue_not_durable", "initialised_twice", "queue_dropped"]);
        let c = check_sdk_health(&[r]);
        assert_eq!(c.status, Status::Fail);
        assert!(c.cause.unwrap().contains("native module"));
        // A browser without the native module is not a problem.
        assert!(health_problems(&json!({ "platform": "web", "attributes": { "capabilities": { "native_module": false } } })).is_empty());
    }

    #[test]
    fn a_node_backend_run_from_source_is_not_a_symbolication_failure() {
        let (node, bundled) = ("0190a1b2-0000-7000-8000-000000000001", "0190a1b2-0000-7000-8000-000000000002");
        let group = |id: &str, n: i64| json!({ "artifact_set_id": null, "platform": "node", "release": "api@1", "status": "missing_artifact", "events": n, "example_event_id": id });
        // The report of a Node process running its source: no lookup, nothing to symbolicate.
        let source = json!({ "event_id": node, "platform": "node", "lookups": [],
                             "artifacts_not_applicable": { "reason": "node_source_run", "explanation": "…" } });
        let s = json!({ "by_status": { "missing_artifact": 4, "symbolicated": 2 }, "unresolved": [group(node, 4)] });
        let c = check_symbolication(&s, std::slice::from_ref(&source));
        assert_eq!(c.status, Status::Pass, "{}", c.summary);
        assert!(c.summary.contains("4 from a Node process running its source"), "{}", c.summary);
        assert_eq!(c.evidence["not_applicable"], 4);

        // A bundled Node server without a set id beside it is still the finding.
        let built = json!({ "event_id": bundled, "platform": "node",
                            "lookups": [{ "kind": "artifact_set", "identity": { "type": "artifact_set_id", "value": null },
                                          "now": { "reason": "no_artifact_set_id", "explanation": "the event carries no build identity" }, "fix": "start Node with --enable-source-maps …" }] });
        let s = json!({ "by_status": { "missing_artifact": 5 }, "unresolved": [group(node, 4), group(bundled, 1)] });
        let c = check_symbolication(&s, &[source.clone(), built]);
        assert_eq!(c.status, Status::Fail);
        assert!(c.summary.starts_with("1 of 5 error(s) unresolved") && c.summary.contains("no_artifact_set_id"), "{}", c.summary);

        // An unresolved group whose event was not reported is not exempted.
        let s = json!({ "by_status": { "missing_artifact": 5 }, "unresolved": [group(node, 4), group(bundled, 1)] });
        let c = check_symbolication(&s, &[source]);
        assert_eq!(c.status, Status::Warn, "{}", c.summary);
        assert!(c.summary.starts_with("1 of 5 error(s) unresolved"), "{}", c.summary);
    }

    #[test]
    fn a_mobile_app_to_backend_trace_is_checked_like_a_browser() {
        let evidence = |platforms: Value, examined: i64, joined: i64, inbound: i64| {
            json!({ "web_errors": 0, "client_errors": 0, "client_platforms": [], "examined": 0, "joined_server": 0,
                    "server_events_in_window": 12, "server_requests_with_inbound_trace": inbound,
                    "requests": { "examined": examined, "joined_server": joined, "platforms": platforms } })
        };
        // An Expo app's failed request whose server span continued its trace: pass, not unknown.
        let c = check_trace_link(&evidence(json!(["ios"]), 2, 2, 3));
        assert_eq!(c.status, Status::Pass, "{}", c.summary);
        assert_eq!(c.summary, "all 2 failed app request(s) with a trace joined a server trace");
        assert_eq!(c.title, "client → backend trace");

        // The backend never saw `traceparent`: the app fix names tracePropagationTargets, not CORS.
        let c = check_trace_link(&evidence(json!(["android"]), 1, 0, 0));
        assert_eq!(c.status, Status::Fail);
        assert!(c.summary.contains("1 of 1 failed app request(s)"), "{}", c.summary);
        let fix = c.fix.unwrap();
        assert!(fix.contains("tracePropagationTargets") && !fix.contains("CORS"), "{fix}");

        // Traced app errors are examined first, as for a browser.
        let t = json!({ "web_errors": 0, "client_errors": 3, "client_platforms": ["ios"], "examined": 3, "joined_server": 1,
                        "server_events_in_window": 5, "server_requests_with_inbound_trace": 1, "requests": { "examined": 0, "joined_server": 0, "platforms": [] } });
        let c = check_trace_link(&t);
        assert_eq!(c.status, Status::Warn);
        assert!(c.summary.contains("2 of 3 traced app error(s)"), "{}", c.summary);

        // App errors not raised from a request: warn, like browser errors.
        let t = json!({ "web_errors": 0, "client_errors": 2, "client_platforms": ["android"], "examined": 0, "requests": { "examined": 0, "platforms": [] } });
        let c = check_trace_link(&t);
        assert_eq!(c.status, Status::Warn);
        assert!(c.summary.starts_with("2 app error(s), none tied to a request"), "{}", c.summary);

        // A browser alone keeps the browser wording and fix; both together name both fixes.
        let c = check_trace_link(&evidence(json!(["web"]), 1, 0, 0));
        assert!(c.summary.contains("failed browser request(s)") && c.fix.as_deref().unwrap().contains("CORS"), "{}", c.summary);
        let c = check_trace_link(&evidence(json!(["ios", "web"]), 2, 0, 0));
        assert!(c.summary.contains("failed browser / app request(s)"), "{}", c.summary);
        let fix = c.fix.unwrap();
        assert!(fix.contains("CORS") && fix.contains("hosts in tracePropagationTargets"), "{fix}");

        // Nothing from any client: unknown.
        assert_eq!(check_trace_link(&evidence(json!([]), 0, 0, 0)).status, Status::Unknown);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(ago(12.0), "12 s");
        assert_eq!(ago(-600.0), "10 min");
        assert_eq!(ago(3.0 * 3600.0 + 120.0), "3 h 2 min");
    }
}
