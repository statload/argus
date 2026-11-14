//! G16 — job metrics, operator alarms and the capacity report against real Postgres and a real
//! worker (docs/adr/0027).
//!
//! * Every attempt's wait, run time and outcome reaches `job_metrics` per lane and kind:
//!   completions, failures that are retried and dead-lettered, leases found expired.
//! * A project admin reads only that project's numbers; a read key is refused; another
//!   tenant's jobs never appear (the installation-wide view is the operator's CLI only).
//! * The alarms fire on the condition they name (worker lag, dead letters, symbolication
//!   failures, refused artifacts) and stay quiet on a healthy queue.
//! * The capacity snapshot reads the instance's own traffic and sizes.

use argus_e2e::{Harness, now_iso};
use argus_storage_postgres::job_metrics::MetricsScope;
use argus_storage_postgres::jobs::Lane;
use argus_storage_postgres::ops::{AlarmThresholds, DiskUsage, Level, evaluate};
use argus_storage_postgres::sqlx;
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

fn span(i: usize) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "GET /orders/:id", "occurred_at": now_iso(), "duration_ms": 12,
            "trace_id": format!("{:032x}", i + 1), "span_id": format!("{:016x}", i + 1), "span": { "kind": "server", "status": "ok" } })
}

fn error(i: usize) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "platform": "node", "release": "api@1.0.0",
            "exception": { "values": [{ "type": "TypeError", "message": format!("boom {}", i % 3),
                "stack": { "format": "js", "frames": [{ "function": "handler", "file": "/srv/app.js", "line": 10 + i as u32, "column": 3 }] } }] } })
}

/// Inserts a job directly, with extra columns and their SQL values (fixed test text).
async fn insert_job(h: &Harness, project: Option<Uuid>, kind: &str, columns: &str, values: &str) -> i64 {
    let sql = format!("INSERT INTO jobs (tenant_id, project_id, kind, payload{columns}) VALUES ($1, $2, $3, '{{}}'{values}) RETURNING id");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(h.a.tenant_id).bind(project).bind(kind).fetch_one(h.db.pool()).await.unwrap()
}

#[tokio::test]
async fn every_attempt_reaches_the_metrics_by_lane_and_kind_and_projects_see_only_their_own() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    h.ingest((0..20).map(span).chain((0..5).map(error)).collect(), json!({})).await;
    let (status, _) = h.ingest_as(&b.ingest_key, (100..107).map(span).collect(), json!({})).await;
    assert_eq!(status, 200);
    // A job that always fails, with two attempts: retried once, then dead.
    let bad = insert_job(&h, Some(h.a.project_id), "no_such_kind", ", max_attempts", ", 2").await;
    h.drain().await;
    sqlx::query("UPDATE jobs SET run_at = now() WHERE id = $1").bind(bad).execute(h.db.pool()).await.unwrap();
    h.drain().await;
    let state: String = sqlx::query_scalar("SELECT state FROM jobs WHERE id = $1").bind(bad).fetch_one(h.db.pool()).await.unwrap();
    assert_eq!(state, "dead");

    let all = h.db.job_metrics(MetricsScope::Installation, 600).await.unwrap();
    let kind = |r: &argus_storage_postgres::job_metrics::JobMetricsReport, k: &str| {
        r.kinds.iter().find(|m| m.kind == k).cloned().unwrap_or_else(|| panic!("no {k}: {:?}", r.kinds))
    };
    let spans = kind(&all, "process_event:span");
    assert_eq!((spans.lane, spans.completed, spans.started, spans.failed), (Lane::Event, 27, 27, 0));
    assert_eq!(spans.run.count, 27);
    assert!(spans.run.p50_ms.unwrap() > 0.0 && spans.run.max_ms.unwrap() >= spans.run.p95_ms.unwrap());
    assert!(spans.wait.max_ms.unwrap() >= 0.0);
    let errors = kind(&all, "process_event:error");
    assert_eq!((errors.lane, errors.completed), (Lane::Symbolication, 5));
    let failing = kind(&all, "no_such_kind");
    assert_eq!((failing.lane, failing.started, failing.failed, failing.dead, failing.completed), (Lane::Background, 2, 2, 1, 0));
    let lanes = all.lanes();
    let event_lane = lanes.iter().find(|l| l.lane == Lane::Event).unwrap();
    assert_eq!((event_lane.kind.as_str(), event_lane.completed), ("*", 27));
    assert!(event_lane.busy_slots > 0.0);

    // The project's admin: its own jobs only (20 spans, not tenant B's 7).
    let path = format!("/api/v1/projects/{}/jobs/metrics?minutes=10", h.a.slug);
    let (status, body) = h.get_as(&h.a.admin_key, &path).await;
    assert_eq!(status, 200, "{body}");
    let kinds = body["data"]["kinds"].as_array().unwrap();
    let mine = kinds.iter().find(|k| k["kind"] == "process_event:span").unwrap();
    assert_eq!(mine["completed"], 20);
    assert!(kinds.iter().any(|k| k["kind"] == "no_such_kind" && k["dead"] == 1));
    assert!(body["data"]["lanes"].as_array().unwrap().iter().any(|l| l["kind"] == "*" && l["lane"] == "event"));
    let (status, body_b) = h.get_as(&b.admin_key, &format!("/api/v1/projects/{}/jobs/metrics?minutes=10", b.slug)).await;
    assert_eq!(status, 200);
    let theirs = body_b["data"]["kinds"].as_array().unwrap();
    assert_eq!(theirs.len(), 1, "tenant B sees its own span processing only: {theirs:?}");
    assert_eq!(theirs[0]["completed"], 7);
    // A read key is not enough, and tenant B's admin cannot name tenant A's project.
    assert_eq!(h.get_as(&h.a.read_key, &path).await.0, 403);
    assert_ne!(h.get_as(&b.admin_key, &format!("/api/v1/projects/{}/jobs/metrics", h.a.project_id)).await.0, 200);

    // Tenant-wide jobs (no project) are the operator's: never in a project's answer.
    insert_job(&h, None, "no_such_kind", ", max_attempts", ", 1").await;
    h.drain().await;
    let (_, body) = h.get_as(&h.a.admin_key, &path).await;
    assert_eq!(body["data"]["kinds"].as_array().unwrap().iter().find(|k| k["kind"] == "no_such_kind").unwrap()["dead"], 1);
    let tenant = h.db.job_metrics(MetricsScope::Tenant { tenant_id: h.a.tenant_id }, 600).await.unwrap();
    assert_eq!(kind(&tenant, "no_such_kind").dead, 2);

    // Prometheus (internal endpoint): the same numbers, installation-wide.
    let text = h.http.get(h.url("/metrics")).send().await.unwrap().text().await.unwrap();
    assert!(text.contains("argus_job_completed_5m{lane=\"event\",kind=\"process_event:span\"} 27"), "{text}");
    assert!(text.contains("argus_job_run_seconds_5m{lane=\"event\",kind=\"*\",quantile=\"0.95\"}"), "{text}");
}

#[tokio::test]
async fn the_worker_loop_counts_expired_leases_and_writes_on_its_timer() {
    let h = Harness::start().await;
    // A job a dead worker left behind: running, lease expired, attempts left.
    insert_job(
        &h,
        Some(h.a.project_id),
        "no_such_kind",
        ", state, lease_owner, lease_expires_at, attempts",
        ", 'running', 'gone', now() - interval '1 minute', 1",
    )
    .await;
    let worker = Worker::new(
        h.db.clone(),
        h.blobs.clone(),
        WorkerConfig {
            owner: "ops-loop".into(),
            recover_interval: Duration::from_millis(100),
            metrics_flush_interval: Duration::from_millis(100),
            poll_interval: Duration::from_millis(50),
            retry_base_secs: 3600.0,
            maintenance: false,
            ..Default::default()
        },
    );
    let (stop, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(worker.run(rx));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let m = loop {
        let r = h.db.job_metrics(MetricsScope::Installation, 600).await.unwrap();
        if let Some(k) = r.kinds.iter().find(|k| k.kind == "no_such_kind" && k.lease_expired == 1 && k.failed == 1) {
            break k.clone();
        }
        assert!(std::time::Instant::now() < deadline, "not recorded: {:?}", r.kinds);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // Recovered (not an attempt of this worker), then claimed and failed once by it.
    assert_eq!((m.started, m.failed, m.dead, m.lease_expired), (1, 1, 0, 1));
    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(30), task).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn alarms_fire_on_what_they_name_and_stay_quiet_otherwise() {
    let h = Harness::start().await;
    let t = AlarmThresholds { min_attempts: 3, ..Default::default() };
    let disk = Some(DiskUsage { total_bytes: 100 << 30, free_bytes: 60 << 30 });
    let level = |alarms: &[argus_storage_postgres::ops::Alarm], check: &str| alarms.iter().find(|a| a.check == check).map(|a| a.level);

    // Healthy: traffic processed, nothing waiting.
    h.ingest((0..10).map(span).collect(), json!({})).await;
    h.drain().await;
    let quiet = evaluate(&h.db.alarm_inputs(900).await.unwrap(), disk, &t);
    assert!(quiet.iter().all(|a| a.level == Level::Ok), "{quiet:?}");

    // Worker lag: an event job due for two minutes and no worker taking it.
    h.ingest(vec![span(99)], json!({})).await;
    sqlx::query("UPDATE jobs SET run_at = now() - interval '2 minutes' WHERE state = 'queued' AND kind = 'process_event'").execute(h.db.pool()).await.unwrap();
    // Dead letters: a job that runs out of its single attempt.
    insert_job(&h, Some(h.a.project_id), "no_such_kind", ", max_attempts", ", 1").await;
    let lagging = evaluate(&h.db.alarm_inputs(900).await.unwrap(), disk, &t);
    assert_eq!(level(&lagging, "worker_lag.event"), Some(Level::Alarm), "{lagging:?}");
    h.drain().await;
    let after = evaluate(&h.db.alarm_inputs(900).await.unwrap(), disk, &t);
    assert_eq!(level(&after, "worker_lag.event"), Some(Level::Ok));
    assert_eq!(level(&after, "dead_letters"), Some(Level::Alarm));
    assert_eq!(level(&after, "dead_letters.waiting"), Some(Level::Warn));

    // Symbolication: errors pointing at an artifact set that does not exist, and a refused
    // artifact file.
    let missing: Vec<Value> = (0..4)
        .map(|i| {
            let mut e = error(i);
            e["platform"] = json!("web");
            e["artifact_set_id"] = json!("never-uploaded");
            e["exception"]["values"][0]["stack"]["frames"][0]["file"] = json!("https://app.example.com/assets/app.min.js");
            e
        })
        .collect();
    h.ingest(missing, json!({})).await;
    h.drain().await;
    let junk = b"{\"version\":3,\"mappings\":".to_vec();
    let sha = argus_e2e::sha256(&junk);
    let manifest = json!({ "schema_version": 1, "artifact_set_id": "web-broken-1", "platform": "web", "release": "web@1",
        "files": [{ "kind": "sourcemap", "name": "app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": sha, "size": junk.len() }] });
    assert_eq!(h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&manifest).send().await.unwrap().status(), 201);
    let put = h.http.put(h.url(&format!("/v1/artifact-sets/web-broken-1/files/{sha}"))).bearer_auth(&h.a.upload_key).body(junk).send().await.unwrap();
    assert!(!put.status().is_success());
    let sym = evaluate(&h.db.alarm_inputs(900).await.unwrap(), disk, &t);
    let p = h.a.project_id;
    assert_eq!(level(&sym, &format!("missing_artifacts.{p}")), Some(Level::Warn), "{sym:?}");
    assert_eq!(level(&sym, &format!("artifact_uploads.{p}")), Some(Level::Alarm), "{sym:?}");

    // Disk: the threshold is the operator's.
    let full = evaluate(&h.db.alarm_inputs(900).await.unwrap(), Some(DiskUsage { total_bytes: 100, free_bytes: 5 }), &t);
    assert_eq!(level(&full, "disk"), Some(Level::Alarm));
}

#[tokio::test]
async fn the_capacity_snapshot_reads_traffic_sizes_and_lane_peaks_of_every_tenant() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    h.ingest((0..30).map(span).chain((0..3).map(error)).collect(), json!({})).await;
    h.ingest_as(&b.ingest_key, (200..210).map(span).collect(), json!({})).await;
    h.drain().await;
    let s = h.db.capacity_snapshot().await.unwrap();
    let count = |k: &str| s.events_24h.iter().find(|c| c.kind == k).map_or(0, |c| c.count);
    assert_eq!((count("span"), count("error")), (40, 3));
    assert_eq!(s.events_last_24h(), 43);
    assert!(s.database_bytes > 0 && s.wal_position_bytes > 0.0);
    assert!(s.tables.iter().any(|t| t.name == "events"), "event partitions summed: {:?}", s.tables.iter().map(|t| &t.name).collect::<Vec<_>>());
    assert!(s.tables.iter().all(|t| !t.name.starts_with("events_")));
    let peak = s.lane_peaks_7d.iter().find(|p| p.lane == Lane::Event).expect("event lane peak");
    assert_eq!(peak.completed, 40);
    let r = argus_storage_postgres::capacity::report(
        &s,
        Some(DiskUsage { total_bytes: 30 << 30, free_bytes: 20 << 30 }),
        argus_storage_postgres::capacity::Settings { timeline_days: 14, error_days: 30, slots: vec![(Lane::Event, 4)], disk_alarm_pct: 85.0 },
        None,
    );
    assert!(r.findings.iter().any(|f| f.topic == "traffic" && f.statement.starts_with("43 events")));
    assert!(r.markdown(&s).contains("## Basis"));
}
