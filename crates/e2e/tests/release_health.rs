//! G13 (docs/adr/0030): a real regression, an outage, low traffic and telemetry loss told apart —
//! attribution and release health, the flow error-code signal and its confirmation, SDK drops
//! that withhold an abandonment verdict, fix verification on relevant traffic, timeout
//! explanations, regression rules that hear performance regressions, the run's own start time.
//! Driven through real ingest and the worker, like crates/e2e/tests/flows.rs (whose helpers
//! these are); history is real ingest moved back in time with SQL (`age`).

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use uuid::Uuid;

const R1: &str = "app@1.0.0";
const R2: &str = "app@1.1.0";

/// Bulk traffic would trip the default per-project rate limit, which is not under test here.
async fn start() -> Harness {
    // Buckets are whole hours and "the previous release in the same hours" is asserted below: a
    // test that would straddle the top of the hour waits for it instead of failing once a day.
    let into_hour = chrono::Utc::now().timestamp() % 3600;
    if into_hour > 3600 - 90 {
        tokio::time::sleep(std::time::Duration::from_secs((3600 - into_hour + 1) as u64)).await;
    }
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn mobile(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "ios" })
}

/// One run of an operation as the SDK reports it (`startOperation` → steps → result).
#[derive(Clone)]
struct Run<'a> {
    flow: &'a str,
    session: Option<Uuid>,
    subject: Option<&'a str>,
    /// `completed` | `failed` | `cancelled`, or `None` for a run that never reports a result.
    result: Option<&'a str>,
    code: Option<&'a str>,
    duration_ms: f64,
    critical: bool,
    steps: Vec<&'a str>,
    id: Uuid,
}

impl<'a> Run<'a> {
    fn new(flow: &'a str, result: Option<&'a str>) -> Self {
        Run {
            flow,
            session: Some(Uuid::now_v7()),
            subject: None,
            result,
            code: None,
            duration_ms: 400.0,
            critical: true,
            steps: Vec::new(),
            id: Uuid::now_v7(),
        }
    }

    fn base(&self, name: String) -> Value {
        // The SDK numbers the events of a runtime; two steps in one millisecond are ordered by it.
        static SEQUENCE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut e =
            json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": name, "occurred_at": now_iso(), "operation_id": self.id, "sequence": sequence });
        if let Some(s) = self.session {
            e["session_id"] = json!(s);
        }
        if let Some(s) = self.subject {
            e["subject_id"] = json!(s);
        }
        if self.critical {
            e["attributes"] = json!({ "critical": true });
        }
        e
    }

    fn start_event(&self) -> Value {
        self.base(format!("{}.started", self.flow))
    }

    fn step_events(&self) -> Vec<Value> {
        self.steps.iter().map(|s| self.base((*s).to_string())).collect()
    }

    fn result_event(&self) -> Option<Value> {
        let result = self.result?;
        let mut e = self.base(format!("{}.{result}", self.flow));
        e["duration_ms"] = json!(self.duration_ms);
        e["outcome"] = json!(match result {
            "completed" => "ok",
            "failed" => "error",
            _ => "cancelled",
        });
        if let Some(code) = self.code {
            e["error_code"] = json!(code);
        }
        Some(e)
    }

    fn events(&self) -> Vec<Value> {
        let mut out = vec![self.start_event()];
        out.extend(self.step_events());
        out.extend(self.result_event());
        out
    }
}

async fn send(h: &Harness, key: &str, events: Vec<Value>, defaults: Value) {
    for chunk in events.chunks(180) {
        let (status, body) = h.ingest_as(key, chunk.to_vec(), defaults.clone()).await;
        assert_eq!(status, 200, "{body}");
    }
}

/// `completed` + `failed` runs of a flow in a release, one session each, then the worker.
async fn traffic(h: &Harness, release: &str, flow: &str, completed: usize, failed: usize, code: Option<&str>) {
    let mut events = Vec::new();
    for i in 0..completed + failed {
        let mut run = Run::new(flow, Some(if i < completed { "completed" } else { "failed" }));
        run.code = if i < completed { None } else { code };
        events.extend(run.events());
    }
    send(h, &h.a.ingest_key, events, mobile(release)).await;
    drain(h).await;
}

/// Runs the worker until nothing is left (a drain is bounded).
async fn drain(h: &Harness) {
    loop {
        let o = h.drain().await;
        if o.failed + o.lost > 0 {
            let errors = sqlx::query("SELECT kind, last_error FROM jobs WHERE last_error IS NOT NULL LIMIT 5").fetch_all(h.db.pool()).await.unwrap();
            let errors: Vec<(String, String)> = errors.iter().map(|r| (r.get("kind"), r.get("last_error"))).collect();
            panic!("worker failures {o:?}: {errors:?}");
        }
        if o.completed == 0 {
            break;
        }
    }
}

/// Moves a release's rollup rows `hours` back, as if its traffic had arrived then.
async fn age(h: &Harness, release: &str, hours: i32) {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    for table in ["flow_buckets", "perf_buckets", "release_traffic"] {
        let sql = format!("UPDATE {table} SET bucket_at = bucket_at - make_interval(hours => $2) WHERE release = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(release).bind(hours).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("UPDATE release_scopes SET first_seen_at = first_seen_at - make_interval(hours => $2), last_seen_at = last_seen_at - make_interval(hours => $2) WHERE release = $1")
        .bind(release)
        .bind(hours)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn warned(envelope: &Value, needle: &str) -> bool {
    envelope["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(needle))
}

async fn regression_rule(h: &Harness) -> std::sync::Arc<tokio::sync::Mutex<Vec<(String, String)>>> {
    let (url, seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "regressions", "trigger": "regression", "webhook_url": url, "cooldown_secs": 60 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    seen
}

fn flow_of<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["data"]["flows"].as_array().unwrap().iter().find(|f| f["flow"] == name).unwrap_or_else(|| panic!("flow {name} not listed: {list}"))
}

async fn put_admin(h: &Harness, path: &str, body: Value) -> (u16, Value) {
    let res = h.http.put(h.url(&format!("/api/v1/projects/app{path}"))).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// Arms the tenant sweepers as the worker loop does every 15 s, then lets the worker run them.
async fn sweep(h: &Harness) {
    h.db.ensure_flow_sweepers().await.unwrap();
    drain(h).await;
}

async fn issue_titles(h: &Harness) -> Vec<String> {
    let mut t: Vec<String> = h.get("/issues").await["data"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap().to_string()).collect();
    t.sort();
    t
}

/// An exception captured inside an operation: the SDK stamps it with the operation id.
fn error_in(code: &str, run: &Run) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code, "session_id": run.session, "operation_id": run.id,
            "attributes": { "route": "offer" }, "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } })
}

async fn issue_id(h: &Harness, needle: &str) -> String {
    let list = h.get("/issues").await;
    let found = list["data"].as_array().unwrap().iter().find(|i| i["title"].as_str().unwrap().contains(needle));
    found.unwrap_or_else(|| panic!("no issue matching {needle}: {list}"))["id"].as_str().unwrap().to_string()
}

fn health_of(res: &Value) -> Value {
    res["data"]["scopes"][0]["health"].clone()
}

#[tokio::test]
async fn an_outage_is_named_an_incident_in_both_releases_and_never_a_regression() {
    let h = start().await;
    let seen = regression_rule(&h).await;
    traffic(&h, R1, "checkout", 145, 5, None).await;
    age(&h, R1, 30).await;
    traffic(&h, R1, "checkout", 252, 108, Some("PROVIDER_DOWN")).await;
    traffic(&h, R2, "checkout", 28, 12, Some("PROVIDER_DOWN")).await;
    // The flow is broken and someone is told — as an incident, not as 1.0.0's regression.
    let old = h.get(&format!("/releases/{R1}/regressions")).await;
    let verdict = &old["data"]["scopes"][0]["signals"]["flow_failure"][0];
    assert_eq!(verdict["evidence"]["attribution"], json!({ "verdict": "not_release_specific", "reason": "own_earlier_traffic_was_healthy" }));
    let health = health_of(&old);
    assert_eq!((health["state"].as_str(), health["counts"]["signals_regressed"].as_i64()), (Some("incident"), Some(0)), "{health}");
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    let alert: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(alert["attribution"], "not_release_specific");
    // The new release, no worse than the old one in the same hours, shares the incident.
    let new = h.get(&format!("/releases/{R2}/regressions")).await;
    let health = health_of(&new);
    assert_eq!((health["state"].as_str(), health["counts"]["signals_shared_incident"].as_i64()), (Some("incident"), Some(1)), "{health}");
    let listed = h.get("/releases").await;
    let row = listed["data"].as_array().unwrap().iter().find(|r| r["release"] == R2).unwrap();
    assert_eq!(row["health"][0]["health"]["state"], "incident");
}

#[tokio::test]
async fn a_new_error_code_is_found_while_the_failure_rate_stays_inside_the_floors() {
    let h = start().await;
    // Yesterday: 1 000 offers, 2 % timed out.
    traffic(&h, R1, "offer.submit", 980, 20, Some("TIMEOUT")).await;
    age(&h, R1, 30).await;
    // Today 1.0.0 keeps its 2 %; 1.1.0 times out as often and, new, fails 12 debits in 500 runs:
    // 4 % in total against 2 % next to it — not significant at the level of a failure verdict.
    traffic(&h, R1, "offer.submit", 490, 10, Some("TIMEOUT")).await;
    traffic(&h, R2, "offer.submit", 483, 8, Some("TIMEOUT")).await;
    traffic(&h, R2, "offer.submit", 0, 12, Some("DEBIT_FAILED")).await;
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert!(signals["counts"]["flow_failure"]["worse"].is_null() && signals["regressed"] == 0, "{signals}");
    // The code is significant but not overwhelming: a candidate, no verdict yet.
    assert_eq!(signals["flow_error_code"], json!([]), "{signals}");
    assert_eq!(h.count("SELECT count(*) FROM verdict_candidates WHERE kind = 'flow_error_code' AND key = 'offer.submit#DEBIT_FAILED'").await, 1);
    assert_eq!(health_of(&res)["counts"]["signals_awaiting_confirmation"], 1);
    // The next runs, as they come, show it again (2 in every 50 against none of 1.0.0's runs in the
    // same hours). The confirmation waits for ⌈5 ÷ 2.4 %⌉ = 209 runs counted after the candidate look.
    for _ in 0..6 {
        traffic(&h, R1, "offer.submit", 50, 0, None).await;
        traffic(&h, R2, "offer.submit", 48, 0, None).await;
        traffic(&h, R2, "offer.submit", 0, 2, Some("DEBIT_FAILED")).await;
    }
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let codes = res["data"]["scopes"][0]["signals"]["flow_error_code"].clone();
    let code = &codes[0];
    assert_eq!(code["key"], "offer.submit#DEBIT_FAILED", "{codes}");
    // Either the later runs confirmed it, or by then the whole window was overwhelming on its own.
    assert!(matches!(code["evidence"]["confirmation"]["decided"].as_str(), Some("confirmed" | "immediately")), "{code}");
    assert_eq!(code["evidence"]["attribution"]["verdict"], "release");
    assert_eq!(health_of(&res)["state"], "regressed");
    assert!(issue_titles(&h).await.iter().any(|t| t.starts_with("Flow offer.submit: error code DEBIT_FAILED in")));
    // The timeouts of both releases are no news: no verdict for that code.
    assert!(codes.as_array().unwrap().iter().all(|s| s["key"] != "offer.submit#TIMEOUT"));
}

/// `sdk.health` of one session: what the SDK dropped since it started (wire-v1 §9).
fn health_event(session: Uuid, dropped: i64) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "sdk.health", "occurred_at": now_iso(), "session_id": session,
            "attributes": { "dropped": { "overflow_low": dropped, "sampled_out": 500 } } })
}

#[tokio::test]
async fn runs_that_lost_their_results_in_the_sdk_are_not_judged_abandoned() {
    let h = start().await;
    traffic(&h, R1, "checkout", 145, 5, None).await;
    age(&h, R1, 30).await;
    assert_eq!(put_admin(&h, "/flows/checkout/settings", json!({ "timeout_seconds": 1 })).await.0, 200);
    traffic(&h, R1, "checkout", 87, 3, None).await;
    // 1.1.0: 60 runs, the results of 30 never left the device — its SDK says it dropped 40 events.
    let runs: Vec<Run> = (0..60).map(|_| Run::new("checkout", Some("completed"))).collect();
    let mut events: Vec<Value> = runs.iter().map(Run::start_event).collect();
    events.extend(runs.iter().skip(30).filter_map(Run::result_event));
    events.push(health_event(runs[0].session.unwrap(), 40));
    send(&h, &h.a.ingest_key, events, mobile(R2)).await;
    drain(&h).await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    sweep(&h).await;
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert_eq!((signals["regressed"].as_i64(), signals["counts"]["flow_abandonment"].clone()), (Some(0), json!({ "unreliable_coverage": 1 })), "{signals}");
    let health = health_of(&res);
    // Sampling is not a loss: the 40 count, the 500 sampled-out ones do not.
    assert_eq!((health["state"].as_str(), health["telemetry"]["sdk_dropped"].as_i64()), (Some("telemetry_loss"), Some(40)), "{health}");
    assert_eq!(issue_titles(&h).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_fix_is_verified_only_by_runs_of_the_flow_it_broke() {
    let h = start().await;
    // 1.0.0: 100 checkouts, 10 failed with the exception captured inside the run.
    let mut events = Vec::new();
    for i in 0..100 {
        let mut run = Run::new("checkout", Some(if i < 90 { "completed" } else { "failed" }));
        run.code = (i >= 90).then_some("CARD");
        if i >= 90 {
            events.push(error_in("CARD", &run));
        }
        events.extend(run.events());
    }
    send(&h, &h.a.ingest_key, events, mobile(R1)).await;
    drain(&h).await;
    let issue = issue_id(&h, "CARD failed").await;
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{issue}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved", "resolved_in_release": R2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // 1.1.0: 200 sessions open the app, only 20 of them check out — no CARD error.
    let browsing: Vec<Value> = (0..200)
        .map(|_| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": Uuid::now_v7() }))
        .collect();
    send(&h, &h.a.ingest_key, browsing, mobile(R2)).await;
    traffic(&h, R2, "checkout", 20, 0, None).await;
    let f = h.get(&format!("/issues/{issue}/fix-verification")).await["data"].clone();
    // 220 sessions are more than the pre-fix rate asks for, but the flow ran 20 times of the 30 needed.
    assert_eq!((f["state"].as_str(), f["held_back_by"].as_str()), (Some("awaiting_traffic"), Some("relevant_traffic")), "{f}");
    assert_eq!(
        (f["relevant_traffic"]["flow"].as_str(), f["relevant_traffic"]["required_runs"].as_i64(), f["relevant_traffic"]["runs_since_fix"].as_i64()),
        (Some("checkout"), Some(30), Some(20))
    );
    traffic(&h, R2, "checkout", 10, 0, None).await;
    let f = h.get(&format!("/issues/{issue}/fix-verification")).await["data"].clone();
    assert_eq!((f["state"].as_str(), f["held_back_by"].as_str(), f["coverage"]["telemetry_loss"].as_bool()), (Some("verified"), None, Some(false)), "{f}");
}

#[tokio::test]
async fn timeouts_say_why_and_regression_rules_hear_performance_regressions() {
    let h = start().await;
    traffic(&h, R1, "checkout", 10, 0, None).await;
    let t = flow_of(&h.get("/flows").await, "checkout")["timeout"].clone();
    assert_eq!((t["seconds"].as_i64(), t["source"].as_str()), (Some(1800), Some("default")));
    assert!(t["explanation"].as_str().unwrap().contains("fewer than 30 completed runs"), "{t}");
    assert_eq!(put_admin(&h, "/flows/checkout/settings", json!({ "timeout_seconds": 90 })).await.0, 200);
    let t = flow_of(&h.get("/flows").await, "checkout")["timeout"].clone();
    assert!(t["explanation"].as_str().unwrap().starts_with("90 s: set for this flow by a project admin"), "{t}");

    // A regression rule nobody narrowed hears `warning` issues (slower routes, flows, vitals) …
    regression_rule(&h).await;
    let rules = h.get("/alert-rules").await;
    assert_eq!((rules["data"][0]["min_level"].as_str(), rules["data"][0]["notifies_performance_regressions"].as_bool()), (Some("warning"), Some(true)));
    // … and one that was narrowed to errors says it does not.
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "errors only", "trigger": "regression", "min_level": "error", "webhook_url": "https://example.invalid/hook" }))
        .send()
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert!(warned(&body, "performance regressions"), "{body}");
    assert!(warned(&h.get("/alert-rules").await, "1 regression rule(s)"));
}

#[tokio::test]
async fn a_result_carries_the_runs_start_time_when_its_start_never_arrived() {
    let h = start().await;
    let run = Run::new("checkout", Some("completed"));
    let mut result = run.result_event().unwrap();
    result["attributes"] = json!({ "critical": true, "operation_event": "result", "operation_started_at": "2026-11-14T08:00:00.000Z" });
    send(&h, &h.a.ingest_key, vec![result], mobile(R1)).await;
    drain(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let started: String =
        sqlx::query_scalar("SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS') FROM flow_runs").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(started, "2026-11-14T08:00:00");
}
