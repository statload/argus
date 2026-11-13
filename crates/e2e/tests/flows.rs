//! Business flow impact and regressions beyond error counts (P3 F4/F5, docs/adr/0013).
//! Everything is driven through real ingest and the worker: the rollups, verdicts, issues and
//! alerts asserted here were written by the worker before the first read.
//!
//! Time: buckets are whole hours of the server's receive time, so "last week" cannot be produced
//! by ingesting. Where a test needs history it moves rollup rows that real ingest produced back
//! in time with SQL (`age`), and says so.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::flows::evaluate;
use argus_storage_postgres::regressions::Scope;
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use uuid::Uuid;

const R1: &str = "app@1.0.0";
const R2: &str = "app@1.1.0";
const R3: &str = "app@1.2.0";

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

/// Evaluates the signals of a release scope now, as the worker's job does.
async fn evaluate_now(h: &Harness, release: &str) -> evaluate::Evaluation {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let scope = Scope { environment: "production", platform: "ios", release };
    let e = evaluate::evaluate(&mut tx, h.a.tenant_id, h.a.project_id, &scope, chrono::Utc::now()).await.unwrap().expect("release scope exists");
    tx.commit().await.unwrap();
    e
}

fn warned(envelope: &Value, needle: &str) -> bool {
    envelope["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(needle))
}

fn refs(envelope: &Value) -> Vec<String> {
    envelope["evidence_refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect()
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

#[tokio::test]
async fn a_flow_that_starts_failing_without_exceptions_becomes_one_issue_and_one_alert() {
    let h = start().await;
    let seen = regression_rule(&h).await;

    // 1.0.0: 100 checkouts, 3 declined. 1.1.0: 100 checkouts, 40 declined. Nothing throws.
    traffic(&h, R1, "checkout", 97, 3, Some("DECLINED")).await;
    assert_eq!(h.get("/issues").await["data"], json!([]), "a healthy first release opens nothing");
    traffic(&h, R2, "checkout", 60, 40, Some("DECLINED")).await;
    assert_eq!(h.count("SELECT count(*) FROM error_events").await, 0, "no exception was ever sent");

    // Nobody asked: the issue exists, through the ordinary issue list.
    let issues = h.get("/issues").await;
    let issues = issues["data"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{issues:?}");
    let issue = &issues[0];
    assert_eq!(issue["title"], "Flow checkout: failure rate 40.0 % (baseline 3.0 %), mostly DECLINED");
    assert_eq!((issue["error_type"].as_str(), issue["level"].as_str(), issue["culprit"].as_str()), (Some("FlowFailureRate"), Some("error"), Some("checkout")));
    assert_eq!((issue["state"].as_str(), issue["first_release"].as_str(), issue["occurrence_count"].as_i64()), (Some("new"), Some(R2), Some(40)));
    let issue_id = issue["id"].as_str().unwrap().to_string();

    // The verdict, in the same answer as the error verdicts of the release.
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!((scope["signals"]["status"].as_str(), scope["signals"]["regressed"].as_i64()), (Some("evaluated"), Some(1)));
    let verdict = &scope["signals"]["flow_failure"][0];
    assert_eq!((verdict["signal"].as_str(), verdict["key"].as_str(), verdict["verdict"].as_str()), (Some("flow_failure"), Some("checkout"), Some("regressed")));
    assert_eq!(verdict["issue"]["id"], issue_id.as_str());
    let ev = &verdict["evidence"];
    assert_eq!((ev["unit"].as_str(), ev["finding"].as_str()), (Some("sessions"), Some("worse")));
    assert_eq!(ev["target"]["affected"], 40);
    assert_eq!(ev["target"]["units"], 100);
    assert_eq!((ev["baseline"]["release"].as_str(), ev["baseline"]["affected"].as_i64(), ev["baseline"]["units"].as_i64()), (Some(R1), Some(3), Some(100)));
    assert!(ev["p_value"].as_f64().unwrap() < 1e-9);
    assert_eq!(ev["error_codes"]["target"], json!({ "DECLINED": 40 }));
    // Adoption travels with the verdict.
    assert_eq!(ev["adoption"]["basis"], "sessions");
    assert_eq!((scope["adoption"]["release"].as_i64(), scope["adoption"]["all_releases"].as_i64()), (Some(100), Some(200)));
    assert_eq!(scope["signals"]["flow_abandonment"], json!([]));
    assert_eq!(res["coverage"]["signal_thresholds"]["rate"]["alpha"], 0.001);
    assert!(refs(&res).contains(&"flow:checkout".to_string()) && refs(&res).contains(&format!("issue:{issue_id}")));
    // The release list carries the badge data.
    let list = h.get("/releases").await;
    let entry = list["data"].as_array().unwrap().iter().find(|r| r["release"] == R2).unwrap();
    assert_eq!(entry["signals"][0]["regressed"], 1);
    assert_eq!(list["data"].as_array().unwrap().iter().find(|r| r["release"] == R1).unwrap()["signals"][0]["regressed"], 0);

    // Exactly one alert, through the existing regression rules.
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1, "{got:?}");
    let payload: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(
        (payload["trigger"].as_str(), payload["reason"].as_str(), payload["release"].as_str()),
        (Some("regression"), Some("flow_failure_rate"), Some(R2))
    );
    assert_eq!((payload["baseline_release"].as_str(), payload["signal"].as_str(), payload["key"].as_str()), (Some(R1), Some("flow_failure"), Some("checkout")));
    assert_eq!(payload["issue"]["id"], issue_id.as_str());

    // More of the same, evaluated again and again, past the rule's cooldown: still one issue, one alert.
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE alert_deliveries SET dedup_key = dedup_key || ':expired'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    for _ in 0..3 {
        traffic(&h, R2, "checkout", 6, 4, Some("DECLINED")).await;
    }
    let again = evaluate_now(&h, R2).await;
    assert_eq!((again.opened, again.recovered, again.alerts, again.regressed), (0, 0, 0, 1));
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 1);
    assert_eq!(seen.lock().await.len(), 1);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 1);
    // The issue follows the numbers.
    let detail = h.get(&format!("/issues/{issue_id}")).await;
    assert_eq!(detail["data"]["occurrence_count"], 52);

    // The flow list shows the health; the flow itself shows who is stuck and why.
    let list = h.get("/flows").await;
    let checkout = flow_of(&list, "checkout");
    assert_eq!((checkout["health"].as_str(), checkout["critical"].as_bool()), (Some("regressed"), Some(true)));
    assert_eq!(checkout["open_signals"][0]["issue_id"], issue_id.as_str());
    assert_eq!((checkout["runs"]["started"].as_i64(), checkout["runs"]["failed"].as_i64(), checkout["runs"]["open"].as_i64()), (Some(230), Some(55), Some(0)));
    assert_eq!(list["coverage"]["counts"], "exact");
    let detail = h.get(&format!("/flows/checkout?release={R2}")).await;
    assert_eq!(detail["data"]["totals"]["failed_codes"], json!({ "DECLINED": 52 }));
    assert_eq!(detail["data"]["stuck"]["sessions_not_completed"], 52);
    assert_eq!(detail["data"]["stuck"]["sample"].as_array().unwrap().len(), 20);
    assert_eq!(detail["data"]["stuck"]["sample"][0]["error_code"], "DECLINED");
    assert_eq!(detail["data"]["by_release"].as_array().unwrap().len(), 1);

    // The issue's own flow impact: it is the signal, with the flow before and after.
    let impact = h.get(&format!("/issues/{issue_id}/flow-impact")).await;
    assert_eq!(impact["data"]["status"], "signal");
    assert_eq!((impact["data"]["signals"][0]["signal"].as_str(), impact["data"]["signals"][0]["state"].as_str()), (Some("flow_failure"), Some("open")));
    assert_eq!(impact["data"]["before_after"][0]["flow"], "checkout");
    // The bundle carries the summary.
    let bundle = h.get(&format!("/issues/{issue_id}/bundle")).await;
    assert_eq!(bundle["data"]["flow_impact"]["status"], "signal");
    assert_eq!(bundle["data"]["flow_impact"]["signals"][0]["key"], "checkout");

    // A person resolves the issue. More of the same in this release does not reopen it …
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{issue_id}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE alert_deliveries SET dedup_key = dedup_key || ':expired'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    traffic(&h, R2, "checkout", 6, 4, Some("DECLINED")).await;
    assert_eq!(h.get(&format!("/issues/{issue_id}")).await["data"]["state"], "resolved");
    assert_eq!(seen.lock().await.len(), 1);
    // … a new release that is regressed too does, and is announced once: it did not fix the flow.
    traffic(&h, R3, "checkout", 60, 40, Some("DECLINED")).await;
    let reopened = h.get(&format!("/issues/{issue_id}")).await;
    assert_eq!((reopened["data"]["state"].as_str(), reopened["data"]["last_release"].as_str()), (Some("regressed"), Some(R3)));
    let verdict = h.get(&format!("/releases/{R3}/regressions")).await["data"]["scopes"][0]["signals"]["flow_failure"][0].clone();
    // 1.2.0 is no worse than the broken 1.1.0 next to it — and worse than the last good release, which decides.
    assert_eq!((verdict["evidence"]["decided_by"].as_str(), verdict["evidence"]["baseline"]["release"].as_str()), (Some("baseline"), Some(R1)));
    assert_eq!(
        (verdict["evidence"]["concurrent_previous_release"]["release"].as_str(), verdict["evidence"]["concurrent_previous_release"]["finding"].as_str()),
        (Some(R2), Some("not_worse"))
    );
    assert_eq!(verdict["evidence"]["continues_from"], R2);
    assert_eq!(seen.lock().await.len(), 2);
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 1);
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

#[tokio::test]
async fn a_run_is_abandoned_after_its_timeout_and_a_late_result_takes_it_back() {
    let h = start().await;
    // Only an admin sets a timeout; the value is validated.
    let as_reader = h
        .http
        .put(h.url("/api/v1/projects/app/flows/checkout/settings"))
        .bearer_auth(&h.a.read_key)
        .json(&json!({ "timeout_seconds": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(as_reader.status(), 403);
    assert_eq!(put_admin(&h, "/flows/checkout/settings", json!({ "timeout_seconds": 0 })).await.0, 400);
    assert_eq!(put_admin(&h, "/flows/checkout/settings", json!({ "timeout": 5 })).await.0, 400);
    let (status, set) = put_admin(&h, "/flows/checkout/settings", json!({ "timeout_seconds": 1 })).await;
    assert_eq!((status, set["data"]["timeout"]["seconds"].as_i64(), set["data"]["timeout"]["source"].as_str()), (200, Some(1), Some("setting")));

    // 1.0.0: 60 checkouts, all completed. 1.1.0: 40 completed, 30 that start, track two steps and never report a result.
    traffic(&h, R1, "checkout", 60, 0, None).await;
    let mut events = Vec::new();
    let mut stuck: Vec<Run> = Vec::new();
    for i in 0..70 {
        let mut run = Run::new("checkout", (i < 40).then_some("completed"));
        if i >= 40 {
            run.steps = vec!["checkout.address_entered", "checkout.payment_form_shown"];
            run.subject = Some(if i % 2 == 0 { "user-even" } else { "user-odd" });
            stuck.push(run.clone());
        }
        events.extend(run.events());
    }
    // A flow without a setting or history gets the default: the session inactivity timeout.
    let signup = Run::new("signup", None);
    events.extend(signup.events());
    // The session of that run ends and the app goes to the background: neither is a result.
    events.push(json!({ "event_id": Uuid::now_v7(), "kind": "lifecycle", "name": "app.background", "occurred_at": now_iso(), "session_id": signup.session }));
    events.push(json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.end", "occurred_at": now_iso(), "session_id": signup.session }));
    send(&h, &h.a.ingest_key, events, mobile(R2)).await;
    drain(&h).await;

    // Nothing is abandoned before somebody looked at the deadlines: the runs are open, and in no rate.
    let list = h.get(&format!("/flows?release={R2}")).await;
    let checkout = flow_of(&list, "checkout");
    assert_eq!(
        (checkout["runs"]["started"].as_i64(), checkout["runs"]["open"].as_i64(), checkout["runs"]["abandoned"].as_i64()),
        (Some(70), Some(30), Some(0))
    );
    assert_eq!((checkout["rates"]["completion"].as_f64(), checkout["health"].as_str()), (Some(1.0), Some("ok")));
    assert_eq!(
        (flow_of(&list, "signup")["timeout"]["seconds"].as_i64(), flow_of(&list, "signup")["timeout"]["source"].as_str()),
        (Some(1800), Some("default"))
    );
    assert_eq!(issue_titles(&h).await, Vec::<String>::new());

    // The timeout passes. The sweeper (a worker job) marks the 30 runs; the release is judged again without any event.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    sweep(&h).await;
    let list = h.get(&format!("/flows?release={R2}")).await;
    let checkout = flow_of(&list, "checkout");
    assert_eq!(
        (checkout["runs"]["open"].as_i64(), checkout["runs"]["abandoned"].as_i64(), checkout["runs"]["completed"].as_i64()),
        (Some(0), Some(30), Some(40))
    );
    assert_eq!((checkout["sessions"]["abandoned"].as_i64(), checkout["subjects"]["abandoned"].as_i64()), (Some(30), Some(2)), "30 sessions of 2 subjects");
    assert!((checkout["rates"]["abandonment"].as_f64().unwrap() - 30.0 / 70.0).abs() < 1e-9);
    // The run with the default timeout is still open although its session ended: only the timeout abandons.
    let signup_now = flow_of(&list, "signup");
    assert_eq!((signup_now["runs"]["open"].as_i64(), signup_now["runs"]["abandoned"].as_i64()), (Some(1), Some(0)));
    // The sweeper keeps itself queued while a run is open, and only then.
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'sweep_flows' AND state = 'queued' AND run_at > now()").await, 1);

    // An abandonment regression against 1.0.0 (0 of 60): one issue.
    assert_eq!(issue_titles(&h).await, ["Flow checkout: abandonment rate 42.9 % (baseline 0.0 %)"]);
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let verdict = &res["data"]["scopes"][0]["signals"]["flow_abandonment"][0];
    assert_eq!(
        (verdict["key"].as_str(), verdict["evidence"]["target"]["affected"].as_i64(), verdict["evidence"]["target"]["units"].as_i64()),
        (Some("checkout"), Some(30), Some(70))
    );

    // Who is stuck, and where they stopped.
    let detail = h.get(&format!("/flows/checkout?release={R2}&stuck=abandoned&limit=5")).await;
    let s = &detail["data"]["stuck"];
    assert_eq!((s["sessions_not_completed"].as_i64(), s["subjects_not_completed"].as_i64(), s["runs_examined"].as_i64()), (Some(30), Some(2), Some(30)));
    assert_eq!(s["stopped_at"], json!([{ "step": "checkout.payment_form_shown", "outcome": "abandoned", "runs": 30, "sessions": 30, "subjects": 2 }]));
    let sample = s["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 5);
    assert_eq!(
        (sample[0]["outcome"].as_str(), sample[0]["stopped_at"]["step"].as_str(), sample[0]["steps"].as_i64()),
        (Some("abandoned"), Some("checkout.payment_form_shown"), Some(2))
    );
    assert!(sample[0]["subject_id"].as_str().unwrap().starts_with("user-") && sample[0]["linked_errors"] == json!([]));
    assert!(stuck.iter().any(|r| sample[0]["operation_id"] == json!(r.id)));
    assert!(refs(&detail).iter().any(|r| r.starts_with("operation:")) && refs(&detail).iter().any(|r| r.starts_with("session:")));
    assert_eq!(detail["data"]["timeout"]["source"], "setting");

    // The results arrive after all (the devices were offline): the runs were late, not abandoned.
    let late: Vec<Value> = stuck.iter().map(|r| Run { result: Some("completed"), ..r.clone() }.result_event().unwrap()).collect();
    send(&h, &h.a.ingest_key, late.clone(), mobile(R2)).await;
    drain(&h).await;
    let detail = h.get(&format!("/flows/checkout?release={R2}")).await;
    let runs = &detail["data"]["totals"]["runs"];
    assert_eq!(
        (runs["completed"].as_i64(), runs["abandoned"].as_i64(), runs["late_results"].as_i64(), runs["started"].as_i64()),
        (Some(70), Some(0), Some(30), Some(70))
    );
    assert_eq!(detail["data"]["totals"]["sessions"]["abandoned"], 0);
    assert_eq!(detail["data"]["totals"]["subjects"]["abandoned"], 0);
    assert!(warned(&detail, "30 result(s) arrived after their run had been counted abandoned"));
    // The rate recovered, so the issue is resolved by the data.
    let issues = h.get("/issues").await;
    assert_eq!((issues["data"][0]["state"].as_str(), issues["data"][0]["resolved_in_release"].as_str()), (Some("resolved"), Some(R2)));
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert_eq!(
        (signals["regressed"].as_i64(), signals["recovered"][0]["key"].as_str(), signals["recovered"][0]["verdict"].as_str()),
        (Some(0), Some("checkout"), Some("recovered"))
    );
    // The same events once more are duplicates and change nothing.
    send(&h, &h.a.ingest_key, late, mobile(R2)).await;
    drain(&h).await;
    assert_eq!(h.get(&format!("/flows/checkout?release={R2}")).await["data"]["totals"]["runs"]["completed"], 70);

    // Rollups agree with the runs they summarize.
    assert_eq!(h.count(BUCKET_DRIFT).await, 0);
}

/// Buckets whose run counters disagree with the runs counted in them.
const BUCKET_DRIFT: &str = "SELECT count(*) FROM flow_buckets b
     CROSS JOIN LATERAL (
       SELECT count(*) AS started, count(*) FILTER (WHERE r.outcome = 'completed') AS completed, count(*) FILTER (WHERE r.outcome = 'failed') AS failed,
              count(*) FILTER (WHERE r.outcome = 'cancelled') AS cancelled, count(*) FILTER (WHERE r.outcome = 'abandoned') AS abandoned,
              count(DISTINCT r.session_id) AS sessions
       FROM flow_runs r
       WHERE r.counted AND r.flow = b.flow AND r.environment = b.environment AND r.platform = b.platform AND r.release = b.release AND r.bucket_at = b.bucket_at) runs
     WHERE (b.started, b.completed, b.failed, b.cancelled, b.abandoned) <> (runs.started, runs.completed, runs.failed, runs.cancelled, runs.abandoned)
        OR b.sessions_started <> runs.sessions";

#[tokio::test]
async fn events_in_any_order_count_a_run_once() {
    let h = start().await;
    // The result is processed before the start (another batch, another worker).
    let refund = Run::new("refund", Some("completed"));
    send(&h, &h.a.ingest_key, vec![refund.result_event().unwrap()], mobile(R1)).await;
    drain(&h).await;
    let runs = h.get("/flows/refund").await["data"]["totals"]["runs"].clone();
    assert_eq!((runs["started"].as_i64(), runs["completed"].as_i64(), runs["implied_starts"].as_i64()), (Some(1), Some(1), Some(1)));
    send(&h, &h.a.ingest_key, vec![refund.start_event()], mobile(R1)).await;
    drain(&h).await;
    let runs = h.get("/flows/refund").await["data"]["totals"]["runs"].clone();
    assert_eq!(
        (runs["started"].as_i64(), runs["completed"].as_i64(), runs["implied_starts"].as_i64(), runs["open"].as_i64()),
        (Some(1), Some(1), Some(0), Some(0))
    );

    // A second, different result of the same run is ignored: one run has one outcome.
    let mut twice = Run::new("refund", Some("failed"));
    twice.code = Some("LIMIT");
    let mut events = twice.events();
    events.push(Run { result: Some("completed"), ..twice.clone() }.result_event().unwrap());
    events.push(Run { result: Some("cancelled"), ..twice.clone() }.result_event().unwrap());
    send(&h, &h.a.ingest_key, events, mobile(R1)).await;
    drain(&h).await;
    let runs = h.get("/flows/refund").await["data"]["totals"]["runs"].clone();
    assert_eq!(runs["started"], 2);
    assert_eq!(runs["completed"].as_i64().unwrap() + runs["failed"].as_i64().unwrap() + runs["cancelled"].as_i64().unwrap(), 2, "{runs}");

    // A step named like a result, processed before the operation's own start, is first taken
    // for a run of a flow of its own. The start puts it right.
    let wizard = Run::new("wizard", Some("completed"));
    let mut step = wizard.base("payment.completed".into());
    step["duration_ms"] = json!(900.0);
    send(&h, &h.a.ingest_key, vec![step], mobile(R1)).await;
    drain(&h).await;
    assert_eq!(h.get("/flows/payment").await["data"]["totals"]["runs"]["completed"], 1);
    // The operation's own result arrives next, still before its start: which of the two
    // result-shaped events is the step cannot be known yet, so it is set aside.
    send(&h, &h.a.ingest_key, vec![wizard.result_event().unwrap()], mobile(R1)).await;
    drain(&h).await;
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/flows/wizard").await.0, 404);
    send(&h, &h.a.ingest_key, vec![wizard.start_event()], mobile(R1)).await;
    drain(&h).await;
    let payment = h.get("/flows/payment").await["data"]["totals"].clone();
    assert_eq!(
        (payment["runs"]["started"].as_i64(), payment["runs"]["completed"].as_i64(), payment["sessions"]["started"].as_i64()),
        (Some(0), Some(0), Some(0))
    );
    assert_eq!(payment["duration_ms"]["samples"], 0);
    let wizard_now = h.get("/flows/wizard").await["data"]["totals"]["runs"].clone();
    assert_eq!((wizard_now["started"].as_i64(), wizard_now["completed"].as_i64(), wizard_now["implied_starts"].as_i64()), (Some(1), Some(1), Some(0)));
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let row = sqlx::query("SELECT flow, last_step FROM flow_runs WHERE operation_id = $1").bind(wizard.id).fetch_one(&mut *tx).await.unwrap();
        assert_eq!((row.get::<String, _>("flow"), row.get::<Option<String>, _>("last_step")), ("wizard".to_string(), Some("payment.completed".to_string())));
    }

    // Domain events without an operation are not flows.
    send(&h, &h.a.ingest_key, vec![json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "cart.completed", "occurred_at": now_iso() })], mobile(R1))
        .await;
    drain(&h).await;
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/flows/cart").await.0, 404);
    assert_eq!(h.count(BUCKET_DRIFT).await, 0);
}

/// The SDK's own start or result: `attributes.operation_event` (wire-v1 "Operations").
fn marked(mut e: Value, marker: &str) -> Value {
    if !e["attributes"].is_object() {
        e["attributes"] = json!({});
    }
    e["attributes"]["operation_event"] = json!(marker);
    e
}

#[tokio::test]
async fn with_the_sdk_marker_a_step_named_like_a_result_is_never_a_result() {
    let h = start().await;
    let one = |events: Vec<Value>| {
        let h = &h;
        async move {
            for e in events {
                send(h, &h.a.ingest_key, vec![e], mobile(R1)).await;
                drain(h).await;
            }
        }
    };
    // A step named like another flow's result, then the operation's own (marked) result, both
    // before the start: the marker settles at once what the naming rule could only set aside.
    let wizard = Run::new("wizard", Some("completed"));
    let mut step = wizard.base("payment.completed".into());
    step["duration_ms"] = json!(900.0);
    one(vec![step]).await;
    assert_eq!(h.get("/flows/payment").await["data"]["totals"]["runs"]["completed"], 1, "unmarked so far: the naming rule");
    one(vec![marked(wizard.result_event().unwrap(), "result")]).await;
    let payment = h.get("/flows/payment").await["data"]["totals"].clone();
    assert_eq!((payment["runs"]["started"].as_i64(), payment["duration_ms"]["samples"].as_i64()), (Some(0), Some(0)));
    let runs = h.get("/flows/wizard").await["data"]["totals"]["runs"].clone();
    assert_eq!((runs["started"].as_i64(), runs["completed"].as_i64(), runs["implied_starts"].as_i64()), (Some(1), Some(1), Some(1)));
    one(vec![marked(wizard.start_event(), "start")]).await;
    let runs = h.get("/flows/wizard").await["data"]["totals"]["runs"].clone();
    assert_eq!((runs["started"].as_i64(), runs["completed"].as_i64(), runs["implied_starts"].as_i64()), (Some(1), Some(1), Some(0)));

    // A step named exactly like its own operation's result, after the start and before it: once
    // the run is marked, an unmarked event is a step; before, it is taken back when the first
    // marked event arrives.
    let mut order = Run::new("order", Some("failed"));
    order.code = Some("DECLINED");
    one(vec![marked(order.start_event(), "start"), order.base("order.completed".into()), marked(order.result_event().unwrap(), "result")]).await;
    let mut signup = Run::new("signup", Some("failed"));
    signup.code = Some("TAKEN");
    let mut early = signup.base("signup.completed".into());
    early["duration_ms"] = json!(50.0);
    one(vec![early]).await;
    assert_eq!(h.get("/flows/signup").await["data"]["totals"]["runs"]["completed"], 1);
    one(vec![marked(signup.result_event().unwrap(), "result"), marked(signup.start_event(), "start"), signup.base("signup.cancelled".into())]).await;
    for flow in ["order", "signup"] {
        let totals = h.get(&format!("/flows/{flow}")).await["data"]["totals"].clone();
        let runs = &totals["runs"];
        assert_eq!(
            (runs["started"].as_i64(), runs["completed"].as_i64(), runs["failed"].as_i64(), runs["cancelled"].as_i64(), runs["implied_starts"].as_i64()),
            (Some(1), Some(0), Some(1), Some(0), Some(0)),
            "{flow}: {totals}"
        );
        assert_eq!(totals["duration_ms"]["samples"], 0, "{flow}");
    }
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let row = sqlx::query("SELECT outcome, error_code, last_step, marked FROM flow_runs WHERE operation_id = $1")
            .bind(signup.id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            (
                row.get::<String, _>("outcome"),
                row.get::<Option<String>, _>("error_code"),
                row.get::<Option<String>, _>("last_step"),
                row.get::<bool, _>("marked")
            ),
            ("failed".into(), Some("TAKEN".into()), Some("signup.cancelled".into()), true)
        );
    }
    // A marker that contradicts the name is not the SDK's: an app attribute on a step changes nothing.
    let browse = Run::new("browse", Some("completed"));
    one(vec![marked(browse.start_event(), "start"), marked(browse.base("search.completed".into()), "start"), marked(browse.result_event().unwrap(), "result")])
        .await;
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/flows/search").await.0, 404);
    assert_eq!(h.get("/flows/browse").await["data"]["totals"]["runs"]["completed"], 1);
    assert_eq!(h.count(BUCKET_DRIFT).await, 0);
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

#[tokio::test]
async fn a_flow_is_compared_before_and_after_an_issue_appeared() {
    let h = start().await;
    // Yesterday: 100 offer submissions, 3 failed. Real ingest, then moved 30 hours back.
    traffic(&h, R1, "offer.submit", 97, 3, Some("LIMIT")).await;
    age(&h, R1, 30).await;
    // Today the same release starts failing: 30 of 60 runs fail, with the exception captured inside the operation.
    let mut events = Vec::new();
    let mut failing: Vec<(Run, Value)> = Vec::new();
    for i in 0..60 {
        let mut run = Run::new("offer.submit", Some(if i < 30 { "completed" } else { "failed" }));
        if i >= 30 {
            run.code = Some("PRICE_STALE");
            let error = error_in("PRICE_STALE", &run);
            events.push(error.clone());
            failing.push((run.clone(), error));
        }
        events.extend(run.events());
    }
    // Another error in the session of one failing run, outside any operation.
    let (unlucky, unlucky_error) = failing[0].clone();
    let avatar = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": "AVATAR", "session_id": unlucky.session,
                         "attributes": { "route": "profile" }, "exception": { "handled": true, "values": [{ "type": "AppError", "message": "AVATAR failed" }] } });
    events.push(avatar.clone());
    send(&h, &h.a.ingest_key, events, mobile(R1)).await;
    drain(&h).await;

    // The error issue, and — no release in sight — the flow's own issue against its earlier days.
    assert_eq!(
        issue_titles(&h).await,
        ["AppError: AVATAR failed", "AppError: PRICE_STALE failed", "Flow offer.submit: failure rate 50.0 % (baseline 3.0 %), mostly PRICE_STALE"]
    );
    let flow_issue = issue_id(&h, "Flow offer.submit").await;
    let signal = h.get(&format!("/issues/{flow_issue}/flow-impact")).await;
    assert_eq!(signal["data"]["signals"][0]["releases"][0]["evidence"]["baseline"]["kind"], "same_release_earlier");

    // Which flows the error issue's errors happened in.
    let stale = issue_id(&h, "AppError: PRICE_STALE").await;
    let impact = h.get(&format!("/issues/{stale}/flow-impact?window_hours=48")).await;
    let d = &impact["data"];
    assert_eq!((d["status"].as_str(), d["anchor"]["first_release"].as_str()), (Some("flows_affected"), Some(R1)));
    let linked = &d["linked"]["flows"][0];
    assert_eq!((linked["flow"].as_str(), linked["critical"].as_bool(), linked["runs"].as_i64()), (Some("offer.submit"), Some(true), Some(30)));
    assert_eq!((linked["outcomes"].clone(), linked["links"].clone()), (json!({ "failed": 30 }), json!({ "operation_id": 30 })));
    assert_eq!(d["linked"]["operations"], json!({ "of_the_issue": 30, "of_errors_it_provably_caused": 0, "tracked_as_flow_runs": 30 }));
    assert_eq!(impact["coverage"]["linked_runs"], "exact");
    // The flow before and after the issue appeared: 3 of 100 against 30 of 60.
    let ba = &d["before_after"][0];
    assert_eq!((ba["flow"].as_str(), ba["environment"].as_str(), ba["platform"].as_str()), (Some("offer.submit"), Some("production"), Some("ios")));
    assert_eq!(
        (
            ba["before"]["runs"]["settled"].as_i64(),
            ba["before"]["runs"]["failed"].as_i64(),
            ba["after"]["runs"]["settled"].as_i64(),
            ba["after"]["runs"]["failed"].as_i64()
        ),
        (Some(100), Some(3), Some(60), Some(30))
    );
    assert_eq!((ba["before"]["rates"]["completion"].as_f64(), ba["after"]["rates"]["completion"].as_f64()), (Some(0.97), Some(0.5)));
    let c = &ba["comparisons"];
    assert_eq!(
        (c["failure"]["finding"].as_str(), c["completion"]["finding"].as_str(), c["abandonment"]["finding"].as_str()),
        (Some("worse"), Some("worse"), Some("not_worse"))
    );
    assert!(c["failure"]["p_value"].as_f64().unwrap() < 1e-6);
    // 97 and 30 completed runs are too few to compare durations: said, not guessed.
    assert_eq!(c["duration"]["finding"], "insufficient_data");
    assert_eq!(ba["worse"], json!(["failure", "completion"]));
    assert_eq!(ba["release_mix"]["dominant_release_changed"], false);
    assert!(refs(&impact).contains(&"flow:offer.submit".to_string()));
    // With the default 24 hours there is nothing before: the answer is "insufficient data", not "fine".
    let narrow = h.get(&format!("/issues/{stale}/flow-impact")).await;
    assert_eq!(narrow["data"]["before_after"][0]["before"]["runs"]["settled"], 0);
    assert_eq!(narrow["data"]["before_after"][0]["comparisons"]["failure"]["finding"], "insufficient_data");
    assert!(warned(&narrow, "`insufficient_data` means the comparison could not be made"));

    // Stuck runs carry the error captured inside them; the other error of the session is counted, not attributed.
    let detail = h.get("/flows/offer.submit?stuck=failed&limit=50").await;
    let all = detail["data"]["stuck"]["sample"].as_array().unwrap();
    // Yesterday's three failures threw nothing: a failed run without any linked error.
    assert_eq!(all.iter().filter(|r| r["error_code"] == "LIMIT" && r["linked_errors"] == json!([])).count(), 3);
    let sample: Vec<&Value> = all.iter().filter(|r| r["error_code"] == "PRICE_STALE").collect();
    assert_eq!((all.len(), sample.len()), (33, 30));
    assert!(sample.iter().all(|r| r["linked_errors"][0]["issue_id"] == stale.as_str() && r["linked_errors"][0]["link"] == "operation_id"));
    let run = sample.iter().find(|r| r["operation_id"] == json!(unlucky.id)).unwrap();
    assert_eq!((run["session_errors_not_attributed"].as_i64(), run["linked_errors"].as_array().unwrap().len()), (Some(1), 1));
    assert_eq!(sample.iter().filter(|r| r["session_errors_not_attributed"] == 0).count(), 29);
    assert!(warned(&detail, "which is not evidence that they belong to it"));

    // A proven causal link (docs/adr/0011; stored here as the link job would store it) attaches the
    // cause to the run's error, and the flow to the causing issue.
    let avatar_issue = issue_id(&h, "AppError: AVATAR").await;
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query(
            "INSERT INTO causal_links (tenant_id, project_id, cause_event_id, effect_event_id, cause_issue_id, effect_issue_id, strength, rule, received_at)
             VALUES ($1, $2, $3::uuid, $4::uuid, $5::uuid, $6::uuid, 'proven', 'same_capture', now())",
        )
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .bind(avatar["event_id"].as_str().unwrap())
        .bind(unlucky_error["event_id"].as_str().unwrap())
        .bind(&avatar_issue)
        .bind(&stale)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let detail = h.get("/flows/offer.submit?stuck=failed&limit=50").await;
    let run = detail["data"]["stuck"]["sample"].as_array().unwrap().iter().find(|r| r["operation_id"] == json!(unlucky.id)).unwrap().clone();
    let cause = &run["linked_errors"][0]["caused_by"][0];
    assert_eq!(
        (cause["issue_id"].as_str(), cause["strength"].as_str(), cause["rule"].as_str()),
        (Some(avatar_issue.as_str()), Some("proven"), Some("same_capture"))
    );
    let through = h.get(&format!("/issues/{avatar_issue}/flow-impact?window_hours=48")).await;
    assert_eq!(
        (through["data"]["status"].as_str(), through["data"]["linked"]["flows"][0]["links"].clone()),
        (Some("flows_affected"), json!({ "proven_causal_link": 1 }))
    );
    assert_eq!(through["data"]["linked"]["operations"]["of_errors_it_provably_caused"], 1);

    // The bundle and the handoff carry the summary; the flow is citable from both.
    let bundle = h.get(&format!("/issues/{stale}/bundle")).await;
    let f = &bundle["data"]["flow_impact"];
    assert_eq!(
        (f["status"].as_str(), f["flows"][0]["flow"].as_str(), f["flows"][0]["runs"].as_i64()),
        (Some("flows_affected"), Some("offer.submit"), Some(30))
    );
    assert!(refs(&bundle).contains(&"flow:offer.submit".to_string()));
    let handoff = h.get(&format!("/issues/{stale}/handoff")).await;
    assert_eq!(handoff["data"]["evidence"]["flow_impact"]["status"], "flows_affected");
    assert!(handoff["data"]["evidence_refs"].as_array().unwrap().contains(&json!("flow:offer.submit")));
    // An unknown issue is a 404, not an empty success.
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{}/flow-impact", Uuid::now_v7())).await.0, 404);
}

#[tokio::test]
async fn a_staged_release_gets_no_verdict_until_it_can_be_compared_like_with_like() {
    let h = start().await;
    let seen = regression_rule(&h).await;
    // 1.0.0 the day before: 150 checkouts, 5 failed (real ingest, moved 30 hours back).
    traffic(&h, R1, "checkout", 145, 5, None).await;
    age(&h, R1, 30).await;

    // The rollout starts: 1.1.0 gets 10 sessions (4 fail), 1.0.0 the other 90 (3 fail).
    traffic(&h, R1, "checkout", 87, 3, None).await;
    traffic(&h, R2, "checkout", 6, 4, None).await;
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!(
        (scope["adoption"]["share"].as_f64(), scope["adoption"]["stage"].as_str(), scope["adoption"]["basis"].as_str()),
        (Some(0.1), Some("staged"), Some("sessions"))
    );
    assert_eq!((scope["adoption"]["release"].as_i64(), scope["adoption"]["all_releases"].as_i64()), (Some(10), Some(100)));
    // 4 of 10 failing looks terrible and proves nothing yet: no verdict, and the answer says why.
    assert_eq!(scope["signals"]["counts"]["flow_failure"], json!({ "awaiting_adoption": 1 }));
    assert_eq!(scope["signals"]["regressed"], 0);
    assert!(warned(&res, "the release carries 10.0 % of the scope's sessions in the last 24 hours (10 of 100)"));
    assert_eq!(issue_titles(&h).await, Vec::<String>::new());
    let impact = h.get(&format!("/releases/{R2}/flow-impact")).await;
    let flow = &impact["data"]["scopes"][0]["flows"][0];
    assert_eq!((flow["flow"].as_str(), flow["comparisons"]["failure"]["status"].as_str()), (Some("checkout"), Some("awaiting_adoption")));
    assert_eq!(flow["comparisons"]["failure"]["target"]["units"], 10);

    // Volume arrives, still at 10 % of the traffic: 1.1.0 fails half its checkouts, 1.0.0 next to it does not.
    traffic(&h, R1, "checkout", 436, 14, None).await; // 1.0.0 today: 17 of 540
    traffic(&h, R2, "checkout", 24, 26, None).await; // 1.1.0: 30 of 60
    assert_eq!(issue_titles(&h).await, ["Flow checkout: failure rate 50.0 % (baseline 3.1 %)"]);
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let scope = &res["data"]["scopes"][0];
    let verdict = &scope["signals"]["flow_failure"][0];
    let ev = &verdict["evidence"];
    // Compared with the previous release in the same hours, not with its yesterday.
    assert_eq!((ev["baseline"]["kind"].as_str(), ev["baseline"]["release"].as_str()), (Some("concurrent"), Some(R1)));
    assert_eq!(
        (ev["baseline"]["affected"].as_i64(), ev["baseline"]["units"].as_i64(), ev["target"]["affected"].as_i64(), ev["target"]["units"].as_i64()),
        (Some(17), Some(540), Some(30), Some(60))
    );
    assert_eq!(ev["decided_by"], "baseline");
    // The adoption level is part of the verdict.
    assert_eq!((ev["adoption"]["share"].as_f64(), ev["adoption"]["stage"].as_str()), (Some(0.1), Some("staged")));
    assert_eq!((scope["adoption"]["release"].as_i64(), scope["adoption"]["all_releases"].as_i64()), (Some(60), Some(600)));
    assert!(verdict["alerted_at"].is_string());
    assert_eq!(seen.lock().await.len(), 1);
    let impact = h.get(&format!("/releases/{R2}/flow-impact")).await;
    let scope = &impact["data"]["scopes"][0];
    assert_eq!((scope["flows"][0]["before"]["kind"].as_str(), scope["flows"][0]["before"]["degraded"].as_bool()), (Some("concurrent"), Some(false)));
    assert!(
        scope["adoption_by_day"].as_array().unwrap().iter().any(|d| d["releases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["release"] == R2 && r["sessions"] == 60))
    );
    // The old release is not blamed for anything.
    assert_eq!(h.get(&format!("/releases/{R1}/regressions")).await["data"]["scopes"][0]["signals"]["regressed"], 0);
}

#[tokio::test]
async fn an_outage_that_hits_both_releases_is_not_the_new_releases_regression() {
    let h = start().await;
    let seen = regression_rule(&h).await;
    // 1.0.0 the day before: 150 checkouts, 5 failed (real ingest, moved 30 hours back).
    traffic(&h, R1, "checkout", 145, 5, None).await;
    age(&h, R1, 30).await;

    // Today a payment provider is down for everybody: 30 % fail on 1.0.0 and on the new 1.1.0 alike.
    traffic(&h, R1, "checkout", 252, 108, Some("PROVIDER_DOWN")).await;
    traffic(&h, R2, "checkout", 28, 12, Some("PROVIDER_DOWN")).await;
    // The flow is broken and has its issue — opened against 1.0.0's own earlier days, no release involved.
    assert_eq!(issue_titles(&h).await, ["Flow checkout: failure rate 30.0 % (baseline 3.3 %), mostly PROVIDER_DOWN"]);
    let old = h.get(&format!("/releases/{R1}/regressions")).await["data"]["scopes"][0]["signals"]["flow_failure"][0].clone();
    assert_eq!((old["evidence"]["baseline"]["kind"].as_str(), old["evidence"]["baseline"]["release"].as_str()), (Some("same_release_earlier"), Some(R1)));
    assert_eq!(seen.lock().await.len(), 1);
    // The new release was compared with the old one in the same hours and is no worse — which is
    // reported as exactly that: the yardstick is itself broken, so it is no statement about health.
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert_eq!((signals["regressed"].as_i64(), signals["counts"]["flow_failure"].clone()), (Some(0), json!({ "not_worse": 1 })));
    let impact = h.get(&format!("/releases/{R2}/flow-impact")).await;
    let failure = &impact["data"]["scopes"][0]["flows"][0]["comparisons"]["failure"];
    assert_eq!(
        (failure["finding"].as_str(), failure["decided_by"].as_str(), failure["regressed"].as_bool()),
        (Some("not_worse"), Some("degraded_concurrent"), Some(false))
    );
    assert_eq!(
        (failure["baseline"]["kind"].as_str(), failure["baseline"]["release"].as_str(), failure["baseline"]["degraded"].as_bool()),
        (Some("concurrent"), Some(R1), Some(true))
    );
    assert_eq!(
        (
            failure["target"]["affected"].as_i64(),
            failure["target"]["units"].as_i64(),
            failure["baseline"]["affected"].as_i64(),
            failure["baseline"]["units"].as_i64()
        ),
        (Some(12), Some(40), Some(108), Some(360))
    );
    assert_eq!(impact["data"]["scopes"][0]["flows"][0]["before"]["degraded"], true);

    // Then the new release adds a failure of its own: 60 % against the old release's 30 % in the same hours.
    // (Hours later in real life; here the rule's cooldown, which would hold back a second message
    // about the same issue within a minute, is moved out of the way.)
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE alert_deliveries SET dedup_key = dedup_key || ':expired'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    traffic(&h, R2, "checkout", 12, 48, Some("CARD_FORM")).await; // 1.1.0: 60 of 100
    // Still one issue for the flow; it now shows the newest regressed release, and that release was announced once.
    assert_eq!(issue_titles(&h).await, ["Flow checkout: failure rate 60.0 % (baseline 30.0 %), mostly CARD_FORM"]);
    let verdict = h.get(&format!("/releases/{R2}/regressions")).await["data"]["scopes"][0]["signals"]["flow_failure"][0].clone();
    assert_eq!((verdict["evidence"]["decided_by"].as_str(), verdict["evidence"]["continues_from"].as_str()), (Some("degraded_concurrent"), Some(R1)));
    assert_eq!(verdict["evidence"]["error_codes"]["target"], json!({ "CARD_FORM": 48, "PROVIDER_DOWN": 12 }));
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 2);
    let second: Value = serde_json::from_str(&got[1].1).unwrap();
    assert_eq!((second["release"].as_str(), second["baseline_release"].as_str(), second["continues_from"].as_str()), (Some(R2), Some(R1), Some(R1)));
    assert_eq!(h.count("SELECT count(*) FROM signal_issues").await, 1);
    assert_eq!(h.count("SELECT incidents::bigint FROM signal_issues").await, 1);
}

fn backend(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "node" })
}

/// `n` server spans of a route around `base_ms` (±20 %, evenly spread).
async fn spans(h: &Harness, release: &str, route: &str, n: usize, base_ms: f64) {
    spans_as(h, &h.a.ingest_key, release, route, n, base_ms).await;
}

async fn spans_as(h: &Harness, key: &str, release: &str, route: &str, n: usize, base_ms: f64) {
    let events = (0..n)
        .map(|i| {
            let trace = Uuid::new_v4().simple().to_string();
            json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": format!("GET {route}"), "occurred_at": now_iso(),
                    "duration_ms": base_ms * (0.8 + 0.4 * (i % 11) as f64 / 10.0), "trace_id": trace, "span_id": &Uuid::new_v4().simple().to_string()[..16],
                    "attributes": { "route": route }, "span": { "kind": "server", "start": now_iso(), "status": "ok" } })
        })
        .collect();
    send(h, key, events, backend(release)).await;
    drain(h).await;
}

#[tokio::test]
async fn a_slower_route_is_a_regression_only_above_the_effect_floor_and_a_later_release_ends_it() {
    let h = start().await;
    // Latency issues are warnings: a rule has to ask for them.
    let (url, seen) = webhook_receiver(200).await;
    let rule = json!({ "name": "regressions", "trigger": "regression", "webhook_url": url, "cooldown_secs": 60, "min_level": "warning" });
    assert_eq!(h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&rule).send().await.unwrap().status(), 200);

    for (route, ms) in [("/api/offers/:id", 200.0), ("/api/health", 40.0), ("/api/fast", 8.0)] {
        spans(&h, "api@1", route, 300, ms).await;
    }
    // api@2: one route twice as slow; one 3 ms slower; one twice as slow but still 16 ms.
    for (route, ms) in [("/api/offers/:id", 400.0), ("/api/health", 43.0), ("/api/fast", 16.0)] {
        spans(&h, "api@2", route, 300, ms).await;
    }
    let titles = issue_titles(&h).await;
    assert_eq!(titles.len(), 1, "{titles:?}");
    assert!(titles[0].starts_with("Route /api/offers/:id: request duration p50 ") && titles[0].contains(" ms (baseline "), "{titles:?}");
    let issues = h.get("/issues").await;
    assert_eq!(
        (issues["data"][0]["error_type"].as_str(), issues["data"][0]["level"].as_str(), issues["data"][0]["platform"].as_str()),
        (Some("RouteDurationRegression"), Some("warning"), Some("node"))
    );
    let issue = issues["data"][0]["id"].as_str().unwrap().to_string();

    let res = h.get("/releases/api@2/regressions").await;
    let scope = &res["data"]["scopes"][0];
    let latency = scope["signals"]["latency"].as_array().unwrap();
    assert_eq!(latency.len(), 1);
    let ev = &latency[0]["evidence"];
    assert_eq!(
        (latency[0]["signal"].as_str(), latency[0]["key"].as_str(), ev["reason"].as_str()),
        (Some("span_duration"), Some("/api/offers/:id"), Some("distribution_shift"))
    );
    assert!((1.8..2.2).contains(&ev["p50_ratio"].as_f64().unwrap()), "{ev}");
    assert_eq!(
        (ev["target"]["samples"].as_i64(), ev["baseline"]["samples"].as_i64(), ev["baseline"]["release"].as_str()),
        (Some(300), Some(300), Some("api@1"))
    );
    assert!(ev["shift"]["p_value"].as_f64().unwrap() < 1e-9 && ev["absolute_floor"] == 50.0);
    // The other two were compared and are not verdicts: 3 ms, and a doubling below the absolute floor.
    assert_eq!(scope["signals"]["counts"]["span_duration"], json!({ "worse": 1, "not_worse": 2 }));
    // A backend has no sessions: adoption is its share of stored events.
    assert_eq!(
        (scope["adoption"]["basis"].as_str(), scope["adoption"]["share"].as_f64(), scope["adoption"]["stage"].as_str()),
        (Some("events"), Some(0.5), Some("majority"))
    );
    let impact = h.get("/releases/api@2/flow-impact").await;
    let compared = impact["data"]["scopes"][0]["latency"].as_array().unwrap();
    assert_eq!(compared.len(), 3);
    let fast = compared.iter().find(|c| c["key"] == "/api/fast").unwrap();
    assert_eq!(fast["finding"], "not_worse");
    assert!(fast["p50_ratio"].as_f64().unwrap() > 1.8, "it did double: {fast}");

    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    let payload: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(
        (payload["reason"].as_str(), payload["signal"].as_str(), payload["key"].as_str()),
        (Some("latency_regressed"), Some("span_duration"), Some("/api/offers/:id"))
    );

    // api@3 is back at the old speed: the regression is superseded and its issue resolved.
    spans(&h, "api@3", "/api/offers/:id", 300, 205.0).await;
    let after = h.get(&format!("/issues/{issue}")).await;
    assert_eq!((after["data"]["state"].as_str(), after["data"]["resolved_in_release"].as_str()), (Some("resolved"), Some("api@3")));
    let res = h.get("/releases/api@2/regressions").await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert_eq!((signals["regressed"].as_i64(), signals["superseded"][0]["superseded_by"].as_str()), (Some(0), Some("api@3")));
    assert_eq!(h.get("/releases/api@3/regressions").await["data"]["scopes"][0]["signals"]["regressed"], 0);
    assert_eq!(seen.lock().await.len(), 1);

    // Vitals land in the same rollups: one page view carries three, an app start and a screen one each.
    let vitals = vec![
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "web_vitals", "occurred_at": now_iso(), "platform": "web",
                "attributes": { "route": "/offers/:id", "lcp": { "value": 2600, "rating": "needs-improvement" }, "inp": { "value": 304 }, "cls": { "value": 0.13 } } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "app_start", "occurred_at": now_iso(), "platform": "ios", "duration_ms": 812,
                "attributes": { "start_type": "cold", "cold_start": { "value": 812, "rating": "good" } } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "app_start", "occurred_at": now_iso(), "platform": "ios",
                "attributes": { "start_type": "cold", "excluded": "prewarmed" } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "screen_vitals", "occurred_at": now_iso(), "platform": "ios",
                "attributes": { "route": "/offers/[id]", "transition": { "value": 180, "rating": "good" } } }),
    ];
    send(&h, &h.a.ingest_key, vitals, json!({ "release": "app@9", "environment": "production" })).await;
    drain(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let rows = sqlx::query("SELECT signal, key, samples, sum FROM perf_buckets WHERE release = 'app@9' ORDER BY signal").fetch_all(&mut *tx).await.unwrap();
    let got: Vec<(String, String, i64, f64)> = rows.iter().map(|r| (r.get("signal"), r.get("key"), r.get("samples"), r.get("sum"))).collect();
    assert_eq!(
        got,
        [
            ("mobile_cold_start".to_string(), "(app)".to_string(), 1, 812.0),
            ("mobile_transition".to_string(), "/offers/[id]".to_string(), 1, 180.0),
            ("web_cls".to_string(), "/offers/:id".to_string(), 1, 130.0),
            ("web_inp".to_string(), "/offers/:id".to_string(), 1, 304.0),
            ("web_lcp".to_string(), "/offers/:id".to_string(), 1, 2600.0),
        ]
    );
}

#[tokio::test]
async fn a_regression_recovers_reopens_and_is_ended_by_a_later_release() {
    let h = start().await;
    let seen = regression_rule(&h).await;
    let expire_cooldown = || async {
        // The rule's cooldown keys the delivery dedup; the once-only guard under test is the verdict row.
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE alert_deliveries SET dedup_key = dedup_key || ':expired'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    };
    // 1.0.0 healthy (60 hours ago), 1.1.0 broken (30 hours ago).
    traffic(&h, R1, "checkout", 97, 3, None).await;
    age(&h, R1, 60).await;
    traffic(&h, R2, "checkout", 60, 40, None).await;
    let issue = issue_id(&h, "Flow checkout").await;
    assert_eq!(seen.lock().await.len(), 1);
    age(&h, R2, 30).await;

    // Today 1.1.0 is fine (a server-side fix): its newest day is judged, not the broken day before it.
    traffic(&h, R2, "checkout", 97, 3, None).await;
    let now = h.get(&format!("/issues/{issue}")).await;
    assert_eq!((now["data"]["state"].as_str(), now["data"]["resolved_in_release"].as_str()), (Some("resolved"), Some(R2)));
    let signals = h.get(&format!("/releases/{R2}/regressions")).await["data"]["scopes"][0]["signals"].clone();
    assert_eq!(
        (signals["regressed"].as_i64(), signals["recovered"][0]["verdict"].as_str(), signals["recovered"][0]["alerted_at"].clone()),
        (Some(0), Some("recovered"), Value::Null)
    );
    assert_eq!(signals["recovered"][0]["evidence"]["recovery"]["target"]["window"], "recent");
    assert_eq!(flow_of(&h.get("/flows").await, "checkout")["health"], "ok");
    assert_eq!(seen.lock().await.len(), 1, "a recovery is not announced as a regression");

    // It breaks again in the same release: the same issue reopens, and this second incident is announced once.
    expire_cooldown().await;
    traffic(&h, R2, "checkout", 55, 45, None).await;
    let now = h.get(&format!("/issues/{issue}")).await;
    assert_eq!(now["data"]["state"], "regressed");
    assert_eq!(issue_titles(&h).await.len(), 1, "one issue per flow and cause, however often it breaks");
    assert_eq!(h.count("SELECT incidents::bigint FROM signal_issues").await, 2);
    assert_eq!(seen.lock().await.len(), 2);
    expire_cooldown().await;
    traffic(&h, R2, "checkout", 11, 9, None).await;
    assert_eq!(seen.lock().await.len(), 2);

    // 1.2.0 is healthy against the last good release (1.1.0 is broken and is not the yardstick): the incident ends.
    traffic(&h, R3, "checkout", 97, 3, None).await;
    let now = h.get(&format!("/issues/{issue}")).await;
    assert_eq!((now["data"]["state"].as_str(), now["data"]["resolved_in_release"].as_str()), (Some("resolved"), Some(R3)));
    let signals = h.get(&format!("/releases/{R2}/regressions")).await["data"]["scopes"][0]["signals"].clone();
    assert_eq!((signals["regressed"].as_i64(), signals["superseded"][0]["superseded_by"].as_str()), (Some(0), Some(R3)));
    let impact = h.get(&format!("/releases/{R3}/flow-impact")).await;
    let failure = &impact["data"]["scopes"][0]["flows"][0]["comparisons"]["failure"];
    assert_eq!(
        (failure["finding"].as_str(), failure["baseline"]["release"].as_str(), failure["baseline"]["kind"].as_str()),
        (Some("not_worse"), Some(R1), Some("previous_release"))
    );
    assert_eq!(seen.lock().await.len(), 2);
    // The issue's own view lists what each release did to it.
    let own = h.get(&format!("/issues/{issue}/flow-impact")).await;
    assert_eq!((own["data"]["signals"][0]["state"].as_str(), own["data"]["signals"][0]["incidents"].as_i64()), (Some("recovered"), Some(2)));
    assert_eq!(own["data"]["signals"][0]["releases"][0]["verdict"], "superseded");
}

#[tokio::test]
async fn sampled_flows_are_estimates_and_quota_drops_are_bounds() {
    // Sampling: half the sessions are kept, whole.
    let h = start().await;
    assert_eq!(put_admin(&h, "/settings/ingest", json!({ "sample_rates": { "domain": 0.5 } })).await.0, 200);
    traffic(&h, R1, "checkout", 190, 10, None).await;
    let list = h.get("/flows").await;
    let checkout = flow_of(&list, "checkout");
    let kept = checkout["runs"]["started"].as_i64().unwrap();
    assert!((60..140).contains(&kept), "about half of 200 runs: {kept}");
    // A session is kept or dropped as a whole: every kept run has its result, none looks open or abandoned.
    assert_eq!(
        (checkout["runs"]["settled"].as_i64(), checkout["runs"]["open"].as_i64(), checkout["sessions"]["started"].as_i64()),
        (Some(kept), Some(0), Some(kept))
    );
    let c = &list["coverage"];
    assert_eq!(
        (c["counts"].as_str(), c["completion_rate"].as_str(), c["failure_rate"].as_str(), c["abandonment_rate"].as_str()),
        (Some("lower_bound"), Some("estimate"), Some("estimate"), Some("estimate"))
    );
    assert_eq!(
        (c["reasons"].clone(), c["domain_sample_rate"].as_f64(), c["server_dropped_in_window"]["domain_sampled"].as_i64()),
        (json!(["sampled"]), Some(0.5), Some(2 * (200 - kept)))
    );
    assert!(warned(&list, "`domain` events are sampled server-side at rate 0.5") && warned(&list, "every rate is an estimate"));
    assert_eq!(h.get("/flows/checkout").await["coverage"]["completion_rate"], "estimate");

    // A quota: single events are rejected, so results go missing.
    let h = start().await;
    traffic(&h, R1, "checkout", 60, 0, None).await;
    assert_eq!(put_admin(&h, "/flows/checkout/settings", json!({ "timeout_seconds": 1 })).await.0, 200);
    assert_eq!(put_admin(&h, "/settings/ingest", json!({ "max_per_kind_per_minute": { "domain": 150 } })).await.0, 200);
    // One batch — one quota window: 100 starts, then 100 results of which only 50 fit.
    let runs: Vec<Run> = (0..100).map(|_| Run::new("checkout", Some("completed"))).collect();
    let mut events: Vec<Value> = runs.iter().map(Run::start_event).collect();
    events.extend(runs.iter().map(|r| r.result_event().unwrap()));
    let (status, body) = h.ingest_as(&h.a.ingest_key, events, mobile(R2)).await;
    assert_eq!(status, 200);
    let rejected = body["results"].as_array().unwrap().iter().filter(|r| r["status"] == "rejected" && r["reason"] == "quota_exceeded").count();
    assert_eq!(rejected, 50);
    drain(&h).await;
    // A server persists its drop counters every 10 s; the worker judges a release 30 s after its
    // events. Here both happen at once, so the counters are written first, as they would have been.
    h.server.quota.flush(&h.db).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    sweep(&h).await;

    // 50 runs look abandoned. The answer says the number is an upper bound, and why.
    let list = h.get(&format!("/flows?release={R2}")).await;
    let checkout = flow_of(&list, "checkout");
    assert_eq!((checkout["runs"]["completed"].as_i64(), checkout["runs"]["abandoned"].as_i64()), (Some(50), Some(50)));
    let c = &list["coverage"];
    assert_eq!(
        (c["counts"].as_str(), c["completion_rate"].as_str(), c["failure_rate"].as_str(), c["abandonment_rate"].as_str()),
        (Some("lower_bound"), Some("lower_bound"), Some("estimate"), Some("upper_bound"))
    );
    assert_eq!((c["reasons"].clone(), c["server_dropped_in_window"]["domain_quota_exceeded"].as_i64()), (json!(["quota_exceeded"]), Some(50)));
    assert!(warned(&list, "50 `domain` event(s) were rejected by a quota") && warned(&list, "the abandonment rate an upper bound"));
    // And no abandonment regression is declared on runs whose results the server itself threw away.
    let res = h.get(&format!("/releases/{R2}/regressions")).await;
    let signals = &res["data"]["scopes"][0]["signals"];
    assert_eq!((signals["regressed"].as_i64(), signals["counts"]["flow_abandonment"].clone()), (Some(0), json!({ "unreliable_coverage": 1 })));
    assert!(warned(&res, "abandonment was not judged for 1 flow(s)"));
    assert_eq!(issue_titles(&h).await, Vec::<String>::new());
    let impact = h.get(&format!("/releases/{R2}/flow-impact")).await;
    assert_eq!(impact["data"]["scopes"][0]["flows"][0]["comparisons"]["abandonment"]["quota_dropped_domain_events"], 50);
    assert_eq!(impact["coverage"]["abandonment_rate"], "upper_bound");
}

#[tokio::test]
async fn flows_and_signals_stay_inside_their_tenant() {
    let h = start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    // Tenant A: a regression. Tenant B: the same flow name, healthy, in a project of its own.
    traffic(&h, R1, "checkout", 97, 3, None).await;
    traffic(&h, R2, "checkout", 60, 40, None).await;
    let events: Vec<Value> = (0..40).flat_map(|_| Run::new("checkout", Some("completed")).events()).collect();
    send(&h, &b.ingest_key, events, mobile(R2)).await;
    drain(&h).await;
    // Both tenants' backends serve the same route: route latency rows of each.
    spans(&h, "api@1", "/api/offers", 20, 100.0).await;
    spans_as(&h, &b.ingest_key, "api@1", "/api/offers", 20, 100.0).await;

    // B reads its own project and only its own numbers.
    let (status, list) = h.get_as(&b.read_key, "/api/v1/projects/other/flows").await;
    assert_eq!(status, 200);
    let checkout = flow_of(&list, "checkout");
    assert_eq!((checkout["runs"]["started"].as_i64(), checkout["runs"]["failed"].as_i64(), checkout["health"].as_str()), (Some(40), Some(0), Some("ok")));
    assert_eq!(list["data"]["open_signals"], json!([]));
    assert_eq!(h.get_as(&b.read_key, "/api/v1/projects/other/issues").await.1["data"], json!([]));
    // A's project, issue and release do not exist for B's key — on every new endpoint.
    let issue = issue_id(&h, "Flow checkout").await;
    for path in [
        "/api/v1/projects/app/flows".to_string(),
        "/api/v1/projects/app/flows/checkout".to_string(),
        format!("/api/v1/projects/app/issues/{issue}/flow-impact"),
        format!("/api/v1/projects/app/releases/{R2}/flow-impact"),
        format!("/api/v1/projects/other/issues/{issue}/flow-impact"),
    ] {
        assert_eq!(h.get_as(&b.read_key, &path).await.0, 404, "{path}");
    }
    let foreign = h
        .http
        .put(h.url("/api/v1/projects/app/flows/checkout/settings"))
        .bearer_auth(&b.admin_key)
        .json(&json!({ "timeout_seconds": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 404);
    // A's numbers are untouched by B's traffic.
    assert_eq!(flow_of(&h.get("/flows").await, "checkout")["runs"]["started"], 200);

    // Row level security: a transaction bound to B sees none of A's rows in any of the new tables.
    for table in
        ["flows", "flow_runs", "flow_actors", "flow_buckets", "perf_buckets", "release_traffic", "signal_issues", "release_signals", "release_signal_scopes"]
    {
        let count = |tenant: Uuid| {
            let (db, sql) = (h.db.clone(), format!("SELECT count(*), count(*) FILTER (WHERE tenant_id <> $1) FROM {table}"));
            async move {
                let mut tx = db.tenant_tx(tenant).await.unwrap();
                let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(tenant).fetch_one(&mut *tx).await.unwrap();
                (row.get::<i64, _>(0), row.get::<i64, _>(1))
            }
        };
        let (mine, foreign) = count(b.tenant_id).await;
        assert_eq!(foreign, 0, "{table}: tenant B sees another tenant's rows");
        let (theirs, _) = count(h.a.tenant_id).await;
        if matches!(table, "signal_issues" | "release_signals") {
            assert_eq!((mine, theirs > 0), (0, true), "{table}: only A has a regression");
        } else {
            assert!(mine > 0 && theirs > 0, "{table}: both tenants have rows ({mine}, {theirs})");
        }
    }
    // The sweeper is armed per tenant and never for a tenant without open runs.
    assert_eq!(h.db.ensure_flow_sweepers().await.unwrap(), 0);
    let open = Run::new("checkout", None);
    send(&h, &b.ingest_key, open.events(), mobile(R2)).await;
    drain(&h).await;
    assert_eq!(h.db.ensure_flow_sweepers().await.unwrap(), 1);
    let sweepers = sqlx::query("SELECT tenant_id FROM jobs WHERE kind = 'sweep_flows'").fetch_all(h.db.pool()).await.unwrap();
    assert_eq!(sweepers.iter().map(|r| r.get::<Uuid, _>("tenant_id")).collect::<Vec<_>>(), [b.tenant_id], "B has an open run, A has none");
}

#[tokio::test]
async fn a_release_past_its_observation_window_is_still_watched() {
    let h = start().await;
    // 1.0.0 was first seen 15 days ago — past the 14 days in which error verdicts are computed
    // (docs/adr/0007) — and ten days ago its checkout was healthy.
    traffic(&h, R1, "checkout", 97, 3, None).await;
    age(&h, R1, 240).await;
    let evaluated_at = || async {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let row = sqlx::query("SELECT evaluated_at, first_seen_at < now() - interval '14 days' AS frozen FROM release_scopes WHERE release = $1")
            .bind(R1)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        (row.get::<chrono::DateTime<chrono::Utc>, _>("evaluated_at"), row.get::<bool, _>("frozen"))
    };
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE release_scopes SET first_seen_at = first_seen_at - interval '5 days' WHERE release = $1").bind(R1).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let (before, frozen) = evaluated_at().await;
    assert!(frozen);

    // Today the flow breaks. No new release, no exception.
    traffic(&h, R1, "checkout", 60, 40, None).await;
    assert_eq!(issue_titles(&h).await, ["Flow checkout: failure rate 40.0 % (baseline 3.0 %)"]);
    let verdict = h.get(&format!("/releases/{R1}/regressions")).await["data"]["scopes"][0]["signals"]["flow_failure"][0].clone();
    assert_eq!(
        (verdict["evidence"]["baseline"]["kind"].as_str(), verdict["evidence"]["target"]["window"].as_str()),
        (Some("same_release_earlier"), Some("recent"))
    );
    // The error verdicts of the release stayed frozen: only the signals were evaluated.
    assert_eq!(evaluated_at().await.0, before);
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_release'").await, 0);
}

/// Not a test of behaviour: prints what one signal evaluation of a busy release reads, for
/// docs/STATUS.md. 14 days of hourly buckets for 50 flows and 100 routes in two releases. The
/// rows are synthetic (only the evaluation's reads and writes are measured).
/// `cargo test --release -p argus-e2e --test flows -- --ignored --nocapture measure`
#[tokio::test]
#[ignore = "a measurement; run with --release --ignored --nocapture"]
async fn measure_signal_evaluation() {
    let h = start().await;
    traffic(&h, R1, "checkout", 5, 0, None).await;
    traffic(&h, R2, "checkout", 5, 0, None).await;
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let flows = sqlx::query(
            r#"INSERT INTO flow_buckets (tenant_id, project_id, environment, platform, release, flow, bucket_at, started, completed, failed, abandoned,
                                         sessions_started, sessions_settled, sessions_completed, sessions_failed, sessions_abandoned,
                                         failed_codes, duration_hist, duration_sum_ms)
               SELECT $1, $2, 'production', 'ios', r, 'flow-' || f, date_trunc('hour', now()) - make_interval(hours => hh), 100, 90, 6, 4, 100, 100, 90, 6, 4,
                      '{"DECLINED": 4, "TIMEOUT": 2}'::jsonb, '{"60": 30, "64": 40, "70": 20}'::jsonb, 30000
               FROM unnest($3::text[]) r, generate_series(1, 50) f, generate_series(1, 335) hh"#,
        )
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .bind(vec![R1.to_string(), R2.to_string()])
        .execute(&mut *tx)
        .await
        .unwrap()
        .rows_affected();
        let perf = sqlx::query(
            r#"INSERT INTO perf_buckets (tenant_id, project_id, signal, environment, platform, release, bucket_at, key, samples, sum, hist)
               SELECT $1, $2, 'span_duration', 'production', 'ios', r, date_trunc('hour', now()) - make_interval(hours => hh), '/api/r' || k, 100, 20000,
                      '{"60": 30, "64": 40, "70": 20, "75": 10}'::jsonb
               FROM unnest($3::text[]) r, generate_series(1, 100) k, generate_series(1, 335) hh"#,
        )
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .bind(vec![R1.to_string(), R2.to_string()])
        .execute(&mut *tx)
        .await
        .unwrap()
        .rows_affected();
        sqlx::query("UPDATE release_scopes SET first_seen_at = now() - interval '13 days' WHERE release = $1").bind(R2).execute(&mut *tx).await.unwrap();
        sqlx::query("UPDATE release_scopes SET first_seen_at = now() - interval '20 days' WHERE release = $1").bind(R1).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        println!("signal evaluation over {flows} flow bucket rows and {perf} route bucket rows (2 releases, 14 days)");
    }
    let scope = Scope { environment: "production", platform: "ios", release: R2 };
    let now = chrono::Utc::now();
    let measure = |label: &'static str| {
        let h = &h;
        async move {
            let mut reads = Vec::new();
            let mut view = None;
            for _ in 0..5 {
                let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
                let started = std::time::Instant::now();
                let v = evaluate::compute(&mut tx, h.a.project_id, &scope, now).await.unwrap().unwrap();
                reads.push(started.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(v.comparisons.len(), 51 * 3 + 100, "51 flows × 3 signals + 100 routes");
                view = Some(v);
            }
            reads.sort_by(f64::total_cmp);
            let rows = h.count("SELECT (SELECT count(*) FROM flow_buckets) + (SELECT count(*) FROM perf_buckets)").await;
            let started = std::time::Instant::now();
            let e = evaluate_now(h, R2).await;
            println!(
                "{label}: {rows} bucket rows; compute (read-only): median {:.0} ms, best {:.0} ms; evaluate + persist: {:.0} ms ({} keys judged)",
                reads[2],
                reads[0],
                started.elapsed().as_secs_f64() * 1000.0,
                e.judged
            );
            view.unwrap()
        }
    };
    let hourly = measure("hourly").await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let started = std::time::Instant::now();
    let done = argus_storage_postgres::flows::upkeep::compact(&mut tx, now).await.unwrap();
    tx.commit().await.unwrap();
    println!("compaction (all days at once, as on the first run): {:.0} ms, {done:?}", started.elapsed().as_secs_f64() * 1000.0);
    let compacted = measure("compacted").await;
    assert_eq!(hourly.comparisons, compacted.comparisons);
}

#[tokio::test]
async fn a_busy_scope_is_evaluated_once_per_interval_and_never_left_unjudged() {
    // The worker's interval with production's 30 s debounce.
    const PRODUCTION_INTERVAL: f64 = evaluate::INTERVAL_FACTOR * 30.0;
    assert_eq!(PRODUCTION_INTERVAL, 60.0);
    use argus_storage_postgres::flows::evaluate::Due;
    let h = start().await;
    // Evaluated by the worker as the events arrived (the harness has no debounce, so no interval).
    traffic(&h, R1, "checkout", 30, 0, None).await;
    let scope = Scope { environment: "production", platform: "ios", release: R1 };
    let (tenant, project, now) = (h.a.tenant_id, h.a.project_id, chrono::Utc::now());
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    // With production's interval (two debounces of 30 s) the scope was evaluated too recently:
    // it is not read again now, and ONE evaluation is queued for when the interval ends — the
    // last events of a burst are judged although nothing arrives after them.
    assert_eq!(evaluate::due(&mut tx, tenant, project, &scope, PRODUCTION_INTERVAL, now).await.unwrap(), Due::Deferred);
    assert_eq!(evaluate::due(&mut tx, tenant, project, &scope, PRODUCTION_INTERVAL, now).await.unwrap(), Due::Queued);
    let jobs = sqlx::query("SELECT payload, run_at > now() + interval '50 seconds' AS later FROM jobs WHERE kind = 'evaluate_release'")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    let payload: Value = jobs[0].get("payload");
    assert_eq!(
        (payload["signals_only"].as_bool(), payload["deferred"].as_bool(), payload["release"].as_str(), jobs[0].get::<bool, _>("later")),
        (Some(true), Some(true), Some(R1), true)
    );
    // After the interval it is due again; so is a scope that was never evaluated, and everything without an interval.
    assert_eq!(evaluate::due(&mut tx, tenant, project, &scope, PRODUCTION_INTERVAL, now + chrono::Duration::seconds(61)).await.unwrap(), Due::Now);
    assert_eq!(evaluate::due(&mut tx, tenant, project, &Scope { release: "app@9", ..scope }, PRODUCTION_INTERVAL, now).await.unwrap(), Due::Now);
    assert_eq!(evaluate::due(&mut tx, tenant, project, &scope, 0.0, now).await.unwrap(), Due::Now);
    // An evaluation clears the mark: the next "too soon" queues a new deferred one.
    evaluate::evaluate(&mut tx, tenant, project, &scope, now).await.unwrap();
    assert_eq!(evaluate::due(&mut tx, tenant, project, &scope, PRODUCTION_INTERVAL, now).await.unwrap(), Due::Deferred);
    tx.rollback().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM jobs").await, 0);
}

/// Buckets whose RUN counters disagree with their runs (sessions left out: see the heal below).
const RUN_DRIFT: &str = "SELECT count(*) FROM flow_buckets b
     CROSS JOIN LATERAL (
       SELECT count(*) AS started, count(*) FILTER (WHERE r.outcome = 'completed') AS completed, count(*) FILTER (WHERE r.outcome = 'failed') AS failed,
              count(*) FILTER (WHERE r.outcome = 'cancelled') AS cancelled, count(*) FILTER (WHERE r.outcome = 'abandoned') AS abandoned,
              count(*) FILTER (WHERE NOT r.start_seen) AS implied
       FROM flow_runs r
       WHERE r.counted AND r.flow = b.flow AND r.environment = b.environment AND r.platform = b.platform AND r.release = b.release AND r.bucket_at = b.bucket_at) runs
     WHERE (b.started, b.completed, b.failed, b.cancelled, b.abandoned, b.implied_starts) <> (runs.started, runs.completed, runs.failed, runs.cancelled, runs.abandoned, runs.implied)";

/// A worker of its own that writes a bucket at most once an hour: everything after a bucket's
/// first write waits in its memory until it is flushed (or lost).
fn folding_worker(h: &Harness, owner: &str) -> std::sync::Arc<argus_worker::Worker> {
    argus_worker::Worker::new(
        h.db.clone(),
        h.blobs.clone(),
        argus_worker::WorkerConfig {
            owner: owner.into(),
            concurrency: 1,
            maintenance: false,
            // Evaluations are queued for later and never claimed here: they would flush.
            release_eval_delay_secs: 3600.0,
            rollup_flush_interval: std::time::Duration::from_secs(3600),
            ..Default::default()
        },
    )
}

/// One event, processed by the given worker.
async fn by(h: &Harness, w: &std::sync::Arc<argus_worker::Worker>, event: Value) {
    send(h, &h.a.ingest_key, vec![event], mobile(R1)).await;
    let o = w.run_batch().await.unwrap();
    assert_eq!((o.completed, o.failed, o.lost), (1, 0, 0));
}

async fn runs_of(h: &Harness, flow: &str) -> Value {
    h.get(&format!("/flows/{flow}?release={R1}")).await["data"]["totals"]["runs"].clone()
}

async fn hist_count(h: &Harness, flow: &str, bucket: u16) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query("SELECT COALESCE(sum((duration_hist ->> $2)::bigint), 0)::bigint FROM flow_buckets WHERE flow = $1")
        .bind(flow)
        .bind(bucket.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn bucket_deltas_folded_in_memory_are_exact_across_writes_workers_shutdown_and_a_hard_kill() {
    let h = start().await;
    let (w1, w2) = (folding_worker(&h, "w1"), folding_worker(&h, "w2"));
    let slow = argus_domain::flow::bucket_of(5000.0);

    // w1 writes the `payment` bucket with the first run, then folds the second.
    let mut p0 = Run::new("payment", Some("completed"));
    p0.duration_ms = 100.0;
    by(&h, &w1, p0.start_event()).await;
    by(&h, &w1, p0.result_event().unwrap()).await;
    // A step named like a result, processed before its operation's start: w1 counts it as a run
    // of `payment` (5 s) — in memory.
    let mut x = Run::new("checkout", Some("completed"));
    let mut step = Run { flow: "payment", ..x.clone() };
    step.duration_ms = 5000.0;
    by(&h, &w1, step.result_event().unwrap()).await;
    // w2 sees the start: the run is taken back out of `payment` — w2 never wrote that bucket, so
    // the take-back reaches the row at once, BEFORE the addition it takes back.
    by(&h, &w2, x.start_event()).await;
    assert_eq!(hist_count(&h, "payment", slow).await, -1, "signed, never clamped: the addition is still in w1's memory");
    x.duration_ms = 420.0;
    by(&h, &w2, x.result_event().unwrap()).await;
    for _ in 0..3 {
        let run = Run::new("checkout", Some("completed"));
        by(&h, &w1, run.start_event()).await;
        by(&h, &w1, run.result_event().unwrap()).await;
    }
    assert!(w1.rollups.pending_keys() > 0 && w2.rollups.pending_keys() > 0);
    assert!(h.count(RUN_DRIFT).await > 0, "the buckets lag the runs while deltas wait");
    // Flushed in the "wrong" order: the row is exact whatever reaches it first.
    w2.rollups.flush(&h.db).await.unwrap();
    w1.rollups.flush(&h.db).await.unwrap();
    assert_eq!(h.count(BUCKET_DRIFT).await, 0);
    assert_eq!(hist_count(&h, "payment", slow).await, 0);
    let payment = runs_of(&h, "payment").await;
    assert_eq!((payment["started"].as_i64(), payment["completed"].as_i64(), payment["implied_starts"].as_i64()), (Some(1), Some(1), Some(0)));
    let checkout = runs_of(&h, "checkout").await;
    assert_eq!((checkout["started"].as_i64(), checkout["completed"].as_i64()), (Some(4), Some(4)));

    // Shutdown: what the last jobs folded is written before the worker returns.
    let run = Run::new("checkout", Some("completed"));
    by(&h, &w1, run.start_event()).await;
    by(&h, &w1, run.result_event().unwrap()).await;
    assert_eq!(w1.rollups.pending_keys(), 1);
    let (_stop, stopped) = tokio::sync::watch::channel(true);
    w1.clone().run(stopped).await.unwrap();
    assert_eq!(w1.rollups.pending_keys(), 0);
    assert_eq!(runs_of(&h, "checkout").await["completed"], 5);
    assert_eq!(h.count(BUCKET_DRIFT).await, 0);

    // A hard kill: a third worker folds two runs and is gone before any flush.
    let w3 = folding_worker(&h, "w3");
    for _ in 0..2 {
        let run = Run::new("checkout", Some("completed"));
        by(&h, &w3, run.start_event()).await;
        by(&h, &w3, run.result_event().unwrap()).await;
    }
    drop(w3);
    assert_eq!(runs_of(&h, "checkout").await["completed"], 5, "lost: the bucket deltas since w3's first write");
    assert!(h.count(RUN_DRIFT).await > 0);
    // The runs are durable. Once their hour is two hours old and quiet, maintenance recomputes
    // the run counters from them (time moved with SQL).
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE flow_runs SET received_at = received_at - interval '3 hours', bucket_at = bucket_at - interval '3 hours', updated_at = updated_at - interval '1 hour'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    age(&h, R1, 3).await;
    // Not while a run of the hour was written lately: a delta may still be on its way.
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE flow_runs SET updated_at = now() WHERE ctid = (SELECT ctid FROM flow_runs WHERE flow = 'payment' LIMIT 1)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let (healed, _) = h.db.flow_upkeep(h.a.tenant_id, chrono::Utc::now()).await.unwrap();
    assert_eq!(healed, 0, "a run of that hour was written within the quiet time");
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE flow_runs SET updated_at = now() - interval '1 hour'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let (healed, _) = h.db.flow_upkeep(h.a.tenant_id, chrono::Utc::now()).await.unwrap();
    assert_eq!(healed, 1);
    assert_eq!(h.count(RUN_DRIFT).await, 0);
    let checkout = h.get(&format!("/flows/checkout?release={R1}&hours=6")).await["data"]["totals"].clone();
    assert_eq!((checkout["runs"]["started"].as_i64(), checkout["runs"]["completed"].as_i64()), (Some(7), Some(7)));
    // What the runs cannot say stays lost: the two sessions that first completed in w3's interval.
    assert_eq!(h.count(BUCKET_DRIFT).await, 1);
    // A second pass finds nothing to do.
    assert_eq!(h.db.flow_upkeep(h.a.tenant_id, chrono::Utc::now()).await.unwrap().0, 0);
}

/// Synthetic hour buckets for `release` from `from_hours_ago` up to now (only reads, merges and
/// verdicts are under test). `bad` flows fail and routes are slow in that release.
async fn synthetic_hours(h: &Harness, release: &str, from_hours_ago: i32, bad: bool) {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(
        r#"INSERT INTO flow_buckets (tenant_id, project_id, environment, platform, release, flow, bucket_at, started, completed, failed, abandoned,
                                     sessions_started, sessions_settled, sessions_completed, sessions_failed, sessions_abandoned,
                                     failed_codes, duration_hist, duration_sum_ms)
           SELECT $1, $2, 'production', 'ios', $3, 'flow-' || f, date_trunc('hour', now()) - make_interval(hours => hh),
                  s, s - fl - ab, fl, ab, s, s, s - fl - ab, fl, ab,
                  jsonb_build_object('DECLINED', fl - fl / 3, 'TIMEOUT', fl / 3), jsonb_build_object('60', 10 + hh % 5, '64', 20 + f, CASE WHEN $4 AND f = 2 THEN '80' ELSE '66' END, 5 + hh % 3),
                  (1000 * (hh % 7))::double precision
           FROM generate_series(1, 4) f, generate_series(0, $5) hh,
                LATERAL (SELECT 40 + (hh * f) % 9 AS s, CASE WHEN $4 AND f = 1 THEN 14 + hh % 4 ELSE 1 + (hh + f) % 3 END AS fl, (hh + f) % 2 AS ab) v"#,
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .bind(release)
    .bind(bad)
    .bind(from_hours_ago)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO perf_buckets (tenant_id, project_id, signal, environment, platform, release, bucket_at, key, samples, sum, hist)
           SELECT $1, $2, 'span_duration', 'production', 'ios', $3, date_trunc('hour', now()) - make_interval(hours => hh), '/api/r' || k,
                  60 + hh % 4, (100 * k)::double precision,
                  jsonb_build_object('60', 30 + hh % 4, CASE WHEN $4 AND k = 2 THEN '90' ELSE '64' END, 30)
           FROM generate_series(1, 3) k, generate_series(0, $5) hh"#,
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .bind(release)
    .bind(bad)
    .bind(from_hours_ago)
    .execute(&mut *tx)
    .await
    .unwrap();
    let first_seen = chrono::Utc::now() - chrono::Duration::hours(i64::from(from_hours_ago));
    sqlx::query("UPDATE release_scopes SET first_seen_at = $2 WHERE release = $1").bind(release).bind(first_seen).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn compacting_old_hours_into_days_changes_no_verdict() {
    let h = start().await;
    // Three releases in one scope, each appearing at an hour that is not the start of a day: the
    // days they appeared in are split there. Real traffic creates the release scopes.
    for release in [R1, R2, R3] {
        traffic(&h, release, "flow-0", 1, 0, None).await;
    }
    synthetic_hours(&h, R1, 25 * 24 + 5, false).await;
    synthetic_hours(&h, R2, 9 * 24 + 13, true).await;
    synthetic_hours(&h, R3, 4 * 24 + 7, false).await;
    let now = chrono::Utc::now();
    let view = |release: &'static str| {
        let h = &h;
        async move {
            let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
            let v = evaluate::compute(&mut tx, h.a.project_id, &Scope { environment: "production", platform: "ios", release }, now).await.unwrap().unwrap();
            tx.rollback().await.unwrap();
            v
        }
    };
    let before = (view(R2).await, view(R3).await);
    // The data has verdicts in it, and the windows reach into the days to be compacted.
    let regressed: Vec<(&str, &str)> = before.0.comparisons.iter().filter(|c| c.regressed).map(|c| (c.signal.as_str(), c.key.as_str())).collect();
    assert_eq!(regressed, [("flow_failure", "flow-1"), ("flow_duration", "flow-2"), ("span_duration", "/api/r2")]);
    assert!(before.1.comparisons.iter().any(|c| c.status == "judged" && !c.regressed));
    let rows = || h.count("SELECT (SELECT count(*) FROM flow_buckets) + (SELECT count(*) FROM perf_buckets)");
    let hourly = rows().await;

    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let done = argus_storage_postgres::flows::upkeep::compact(&mut tx, now).await.unwrap();
    tx.commit().await.unwrap();
    let compacted = rows().await;
    assert!(done.rows_removed > 0 && compacted < hourly / 2, "{hourly} hour rows → {compacted} rows ({done:?})");
    // Every stored day starts at midnight or at the hour a release appeared, and covers whole hours.
    assert_eq!(
        h.count(
            "SELECT count(*) FROM flow_buckets WHERE hours > 1 AND bucket_at + make_interval(hours => hours) > date_trunc('day', bucket_at) + interval '1 day'"
        )
        .await,
        0
    );
    assert!(
        h.count("SELECT count(*) FROM flow_buckets WHERE hours > 1 AND bucket_at <> date_trunc('day', bucket_at)").await > 0,
        "a day split where a release appeared"
    );

    assert_eq!((view(R2).await, view(R3).await), before, "the same verdicts, evidence and numbers");
    // Idempotent; and a late write into a compacted day is an hour row that the next run merges.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    assert_eq!(argus_storage_postgres::flows::upkeep::compact(&mut tx, now).await.unwrap().rows_written, 0);
    tx.commit().await.unwrap();
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(
        "INSERT INTO flow_buckets (tenant_id, project_id, environment, platform, release, flow, bucket_at, started, abandoned)
         VALUES ($1, $2, 'production', 'ios', $3, 'flow-3', date_trunc('day', now()) - interval '6 days' + interval '20 hours', 1, 1)",
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .bind(R2)
    .execute(&mut *tx)
    .await
    .unwrap();
    let again = argus_storage_postgres::flows::upkeep::compact(&mut tx, now).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((again.rows_removed, again.rows_written), (2, 1));
    assert_eq!(rows().await, compacted);
}
