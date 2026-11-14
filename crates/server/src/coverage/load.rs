//! Gathers the facts of one assessment and hands them to the model.
//!
//! One function for every scope (issue, event, session) and for every surface that embeds the
//! model (bundle, handoff, recipe): the scopes differ in which events are the focus, never in
//! how a dimension is judged.

use argus_storage_postgres::auth::Project;
use argus_storage_postgres::coverage as store;
use argus_storage_postgres::query as q;
use argus_storage_postgres::{Tx, artifacts, commits, quota as quota_store};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

use super::linkage::{self, RequestLink};
use super::model::{self, BuildFacts, Coverage, Dimension, ErrorFacts, IdentityFacts, RecorderFacts, TelemetryFacts, TimelineDelivery, WindowFacts};
use crate::error::ApiResult;
use crate::query::{TIMELINE_RETENTION_DAYS, minute_floor};
use crate::quota::IngestSettings;

/// Events of the session before the failure that an assessment reads.
pub(crate) const TAIL_EVENTS: i64 = 200;

pub(crate) struct Request {
    /// `scope` of the answer: what was assessed, by id.
    pub scope: Value,
    /// Rows of the focus events (`store::error_facts`, or the `data` of `get_event`); the first
    /// is the primary: its session, runtime and build are the ones looked at.
    pub focus: Vec<Value>,
    /// The session to read, when it is not the primary's (session scope without an error).
    pub session: Option<Uuid>,
    /// False for a session without an error: there is no stack to judge.
    pub expects_error: bool,
    /// `(present, range complete)` when the caller already looked commit data up.
    pub commit_data: Option<Option<(bool, bool)>>,
    /// Issue scope: count subject deletions completed since then.
    pub deletions_since: Option<DateTime<Utc>>,
}

/// The model, and what was read to build it (the recipe is distilled from the same rows).
pub(crate) struct Assessment {
    pub coverage: Coverage,
    pub primary: Option<Value>,
    pub session_id: Option<Uuid>,
    pub tail: Vec<Value>,
    pub requests: HashMap<String, RequestLink>,
    /// `{ artifact_set_id, status, git_sha }` of the primary's build, when it names one.
    pub artifact: Option<Value>,
    pub refs: Vec<String>,
}

fn uuid_of(v: &Value) -> Option<Uuid> {
    v.as_str().and_then(|s| Uuid::parse_str(s).ok())
}

fn time_of(v: &Value) -> Option<DateTime<Utc>> {
    v.as_str().and_then(|s| s.parse().ok())
}

fn is_activity(e: &Value) -> bool {
    matches!(e["kind"].as_str(), Some("navigation" | "lifecycle" | "domain" | "network" | "span"))
}

/// The drop counters of health reports, summed per reason. Counts are client-supplied JSON:
/// only non-negative integers of a plausible size are read.
fn drops(reports: &[Value]) -> BTreeMap<String, i64> {
    let mut out: BTreeMap<String, i64> = BTreeMap::new();
    for r in reports {
        for (reason, n) in r["attributes"]["dropped"].as_object().into_iter().flatten().take(64) {
            if let Some(n) = n.as_i64().filter(|n| (0..=1_000_000_000_000).contains(n)) {
                *out.entry(reason.chars().take(64).collect()).or_default() += n;
            }
        }
    }
    out
}

pub(crate) async fn assess(tx: &mut Tx, project: &Project, r: Request) -> ApiResult<Assessment> {
    let now = Utc::now();
    let since = now - Duration::days(TIMELINE_RETENTION_DAYS + 1);
    let primary = r.focus.first().cloned();
    let p = primary.clone().unwrap_or(Value::Null);
    let raw = &p["raw"];
    let session_id = r.session.or_else(|| uuid_of(&p["session_id"]));
    let platform = p["platform"].as_str().map(str::to_string);
    let server_focus = session_id.is_none() && platform.as_deref() == Some("node");
    let primary_event = uuid_of(&p["event_id"]);
    let occurred = time_of(&p["occurred_at"]);
    let received = time_of(&p["received_at"]);

    // --- the session before the failure -------------------------------------------------------
    let (mut tail, mut more, mut session) = (Vec::new(), false, None);
    if let Some(sid) = session_id {
        session = q::get_session(tx, project.id, sid).await?;
        // Shortly after the failure, as the bundle reads it: a result event stamped with it counts.
        (tail, more) = store::session_tail(tx, project.id, sid, since, occurred.map(|o| o + Duration::seconds(5)), TAIL_EVENTS).await?;
    }
    let expired = received.is_some_and(|rcv| rcv < now - Duration::days(TIMELINE_RETENTION_DAYS));

    // --- what the reporting runtime says about itself -----------------------------------------
    let runtime_id = uuid_of(&p["runtime_id"]).or_else(|| uuid_of(&raw["runtime_id"]));
    let health = store::health_reports(tx, project.id, runtime_id, session_id, since).await?;
    let own = health.iter().find(|h| runtime_id.is_some() && uuid_of(&h["runtime_id"]) == runtime_id).or(health.first());
    let own_attrs = own.map(|h| &h["attributes"]);
    let sdk_sampled = own_attrs.and_then(|a| a["sampled"].as_bool());

    // --- what the server dropped while this evidence arrived ----------------------------------
    let received_times: Vec<DateTime<Utc>> = tail.iter().filter_map(|e| time_of(&e["received_at"])).chain(received).collect();
    let mut server_drops = BTreeMap::new();
    let mut server_window = None;
    if let (Some(first), Some(last)) = (received_times.iter().min(), received_times.iter().max()) {
        let (from, to) = (minute_floor(*first - Duration::minutes(5)), minute_floor(*last + Duration::minutes(6)));
        let summary = quota_store::drop_summary(tx, project.id, from, to).await?;
        for (reason, n) in summary["by_reason"].as_object().into_iter().flatten() {
            server_drops.insert(reason.clone(), n.as_i64().unwrap_or(0));
        }
        server_window = Some((from, to));
    }
    // Sampling is judged with the settings in force while the evidence was received — every
    // version of that window — never with today's alone (docs/adr/0029).
    let current = quota_store::get_ingest_settings(tx, project.id).await?.and_then(|v| serde_json::from_value::<IngestSettings>(v).ok()).unwrap_or_default();
    // The receive times of the evidence itself: a version stored at T applies to what arrives
    // from T on (another server process may keep the older one for `SETTINGS_TTL`).
    let ttl = Duration::from_std(crate::quota::SETTINGS_TTL).unwrap_or_default();
    let (window_from, window_to) = match (received_times.iter().min(), received_times.iter().max()) {
        (Some(first), Some(last)) => (*first - ttl, *last),
        _ => (now, now),
    };
    let versions = quota_store::ingest_settings_in_force(tx, project.id, window_from, window_to).await?;
    let mut sampled_out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut sampling_configured = false;
    let mut sampling_versions = Vec::new();
    for v in &versions {
        let settings = serde_json::from_value::<IngestSettings>(v.settings.clone()).unwrap_or_default();
        sampling_configured |= !settings.sample_rates.is_empty();
        if let Some(sid) = session_id {
            sampled_out.extend(crate::quota::session_sampled_out_kinds(&settings, sid).into_iter().map(str::to_string));
        }
        sampling_versions.push(json!({ "valid_from": v.valid_from, "sample_rates": settings.sample_rates,
                                       "recorded_from_start": !v.bootstrap && v.valid_from <= window_from,
                                       "note": if v.bootstrap { "first recorded version: what was in force before it was not recorded" } else { "" } }));
    }
    let changed_since = versions.last().map_or(!current.sample_rates.is_empty(), |v| {
        serde_json::from_value::<IngestSettings>(v.settings.clone()).unwrap_or_default().sample_rates != current.sample_rates
    });
    let server_sampled_out_kinds: Vec<String> = sampled_out.into_iter().collect();
    // Flood caps (docs/adr/0034 §1): the hours of the evidence in which a cap held issues or
    // alerts, with what each held then; and whether the focus error itself is one of the held.
    let mut flood = Vec::new();
    if let (Some(first), Some(last)) = (received_times.iter().min(), received_times.iter().max()) {
        for t in argus_storage_postgres::flood::trips(tx, project.id, *first, *last).await? {
            flood.push(model::FloodFacts { window_start: t.window_start, caps: t.caps, events_held: t.events_held, alerts_held: t.alerts_held });
        }
    }
    let focus_held = match primary_event {
        Some(id) if p["kind"] == "error" || p["kind"] == "crash" => argus_storage_postgres::flood::held_window(tx, project.id, id).await?,
        _ => None,
    };
    // The flight recorder's own account on the failing event, and how many of the entries it
    // says it sent are stored. Counted only when the whole session up to the failure was read.
    let mut recorder = RecorderFacts::from_value(&p["recorder"]).or_else(|| RecorderFacts::from_value(&raw["recorder"]));
    if let Some(r) = &mut recorder
        && session_id.is_some()
        && !more
        && !expired
    {
        // Entries an earlier error of the session flushed are older than this flush's window.
        let from = occurred.zip(r.window_ms).map(|(at, ms)| at - Duration::milliseconds(ms.min(86_400_000) as i64 + 1));
        let mut stored: BTreeMap<String, u64> = BTreeMap::new();
        for e in tail.iter().filter(|e| from.is_none_or(|from| time_of(&e["occurred_at"]).is_none_or(|at| at >= from))) {
            if let Some(class) = e["attributes"]["argus_recorder"].as_str() {
                *stored.entry(class.to_string()).or_default() += 1;
            }
        }
        r.stored = Some(stored);
    }
    // Per-issue sampling (docs/adr/0041 §2): occurrences of the focus issue kept as counts only.
    let issue_sampled = match uuid_of(&p["issue_id"]) {
        Some(issue) => argus_storage_postgres::noise::sampled_between(tx, project.id, issue, DateTime::<Utc>::UNIX_EPOCH, now).await?,
        None => 0,
    };
    let telemetry = TelemetryFacts {
        issue_sampled,
        has_session: session_id.is_some(),
        health_reports: health.len(),
        sdk_drops: drops(&health),
        sdk_sampled,
        sdk_sample_rate: own_attrs.and_then(|a| a["sample_rate"].as_f64()).filter(|rate| (0.0..=1.0).contains(rate)),
        ring_depth: own_attrs.and_then(|a| a["ring_depth"].as_i64()),
        recorder: recorder.clone(),
        queue_depth: own_attrs.and_then(|a| a["queue_depth"].as_i64()),
        server_drops,
        server_window,
        server_sampled_out_kinds,
        server_sampling_configured: sampling_configured,
        server_sampling_versions: sampling_versions,
        server_sampling_changed_since: changed_since,
        expired,
        flood,
        focus_held,
    };

    // --- requests and their backend handling, by the causal graph engine ----------------------
    let timeline = (session_id.is_some() && !expired).then_some(tail.as_slice());
    let link = linkage::examine(tx, project.id, primary_event, timeline, server_focus).await?;

    // --- errors: the focus, and those of other runtimes the graph links to it -----------------
    let mut errors: Vec<ErrorFacts> = r.focus.iter().map(|row| ErrorFacts::from_row(row, true)).collect();
    if !link.linked_errors.is_empty() {
        errors.extend(store::error_facts(tx, project.id, &link.linked_errors).await?.iter().map(|row| ErrorFacts::from_row(row, false)));
    }

    // --- the build ----------------------------------------------------------------------------
    let release = p["release"].as_str().map(str::to_string);
    let artifact_set_id = p["artifact_set_id"].as_str().map(str::to_string);
    let mut artifact = None;
    let (mut artifact_set_status, mut git_sha_known) = (None, false);
    if let Some(id) = &artifact_set_id {
        let set = artifacts::get_set(tx, project.id, id).await?;
        git_sha_known = set.as_ref().is_some_and(|s| s.git_sha.is_some());
        artifact_set_status = set.as_ref().map(|s| s.status.clone());
        artifact = Some(match &set {
            Some(s) => json!({ "artifact_set_id": id, "status": s.status, "git_sha": s.git_sha, "release": s.release, "dist": s.dist,
                               "runtime_version": s.runtime_version, "update_id": s.update_id, "is_embedded": s.is_embedded }),
            None => json!({ "artifact_set_id": id, "status": "missing" }),
        });
    }
    let commit_data = match (r.commit_data, &release) {
        (Some(known), _) => known,
        (None, Some(release)) => Some(commits::get_set(tx, project.id, release).await?.map_or((false, false), |set| (true, set.range_complete))),
        (None, None) => None,
    };
    let build = BuildFacts { release, artifact_set_id, artifact_set_status, git_sha_known, commit_data };

    let deletions = match r.deletions_since {
        Some(since) => Some(store::completed_deletions_since(tx, project.id, since).await?),
        None => None,
    };
    let identified = match &session {
        Some(s) => Some(s["subject_id"].is_string()),
        None => p["identified"].as_bool(),
    };
    // What retention took from the session: its summary counted more events than are left.
    let (mut session_events_expired, mut session_deletions) = (None, false);
    if let (Some(sid), Some(counted)) = (session_id, session.as_ref().and_then(|s| s["event_count"].as_i64()))
        && counted > 0
        && !expired
    {
        let stored = store::session_stored_events(tx, project.id, sid, counted + 1).await?;
        session_events_expired = Some((counted - stored).max(0));
        // A subject deletion removes the events that name the subject: after a sign-in or
        // sign-out inside the session, that is part of the session (docs/adr/0029).
        if counted > stored
            && let Some(started) = session.as_ref().and_then(|s| time_of(&s["started_at"]))
        {
            session_deletions = store::completed_deletions_since(tx, project.id, started - Duration::days(1)).await? > 0;
        }
    }
    let window = WindowFacts {
        session_events_expired,
        session_deletions,
        server_focus,
        has_session: session_id.is_some(),
        expired,
        events: tail.len(),
        activity_events: tail.iter().filter(|e| is_activity(e)).count(),
        more_before: more,
        limit: TAIL_EVENTS as usize,
        ring_limited: sdk_sampled == Some(false),
        retention_days: TIMELINE_RETENTION_DAYS,
        recorder,
    };

    // A build the artifact storage quota evicted (docs/adr/0034 §3): "missing", and why.
    let eviction = match &build.artifact_set_id {
        Some(id) => artifacts::eviction_of_set(tx, project.id, id).await?,
        None => None,
    };
    let dimensions = vec![
        if r.expects_error {
            let mut d = model::symbolication(&errors);
            if let Some((at, _)) = eviction {
                d.mark_evicted(at);
            }
            d
        } else {
            Dimension::not_applicable(model::SYMBOLICATION, "No error or crash is stored for this session: there is no stack.")
        },
        model::backend_linkage(&link.facts),
        model::telemetry_loss(&telemetry),
        model::delivery(&errors, TimelineDelivery::of(&tail), argus_domain::limits::MAX_FUTURE_SKEW_HOURS),
        model::timeline_window(&window),
        model::identity(&IdentityFacts { server_focus, has_session: session_id.is_some(), identified, deletions }),
        if primary.is_some() {
            model::build_identity(&build)
        } else {
            Dimension::not_applicable(model::BUILD_IDENTITY, "No failing event: no build to identify.")
        },
        model::instrumentation(own_attrs.map(|a| &a["capabilities"]), platform.as_deref().or(own.and_then(|h| h["platform"].as_str()))),
    ];

    let mut refs: Vec<String> = r.focus.iter().filter_map(|row| row["event_id"].as_str().map(|id| format!("event:{id}"))).collect();
    refs.extend(session_id.map(|s| format!("session:{s}")));
    refs.extend(p["trace_id"].as_str().map(|t| format!("trace:{t}")));
    refs.extend(build.artifact_set_id.as_ref().map(|s| format!("artifact_set:{s}")));
    refs.extend(link.linked_errors.iter().map(|id| format!("event:{id}")));
    refs.extend(own.and_then(|h| h["event_id"].as_str()).map(|id| format!("event:{id}")));

    Ok(Assessment { coverage: Coverage { scope: r.scope, dimensions }, primary, session_id, tail, requests: link.requests, artifact, refs })
}
