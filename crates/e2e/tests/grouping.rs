//! Grouping version 2 and the transition from version 1 (docs/adr/0035), end to end: ingest →
//! worker → issues, alerts (a real webhook receiver), the issue API, the per-project setting and
//! the migration that gives existing projects their version.
//!
//! The failures are the ones `@getargus/node` really sent for the full-stack matrix backend
//! (fixtures/grouping/backend-capture.json): a Postgres statement timeout, a unique violation and
//! a lost connection thrown in anonymous tRPC handlers — one issue under v1.

use argus_e2e::{Harness, fixtures, now_iso, webhook_receiver};
use argus_storage_postgres::migrate;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use serde_json::{Value, json};
use uuid::Uuid;

/// A recorded event of the call `label` (fresh id and time), with its batch defaults.
fn recorded(label: &str) -> (Value, Value) {
    let doc: Value = serde_json::from_slice(&std::fs::read(fixtures().join("grouping/backend-capture.json")).unwrap()).unwrap();
    let batch = doc["batches"].as_array().unwrap().iter().find(|b| b["label"] == label).unwrap_or_else(|| panic!("no batch {label}"));
    let mut e = batch["events"][0].clone();
    e["event_id"] = json!(Uuid::now_v7());
    e["occurred_at"] = json!(now_iso());
    for k in ["trace_id", "span_id", "parent_span_id", "session_id", "sequence", "monotonic_ms"] {
        e.as_object_mut().unwrap().remove(k);
    }
    (e, batch["defaults"].clone())
}

/// An error thrown in one named function, its message saying which failure it was.
fn named(message: &str, release: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "release": release, "platform": "node",
            "exception": { "handled": true, "values": [{ "type": "Error", "message": message,
              "stack": { "format": "js", "frames": [{ "function": "submitOffer", "file": "/srv/api/src/offer/submit.ts", "line": 42, "column": 7, "in_app": true }] } }] } })
}

async fn ingest_one(h: &Harness, (event, defaults): (Value, Value)) -> String {
    let id = event["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![event], defaults).await;
    h.drain().await;
    id
}

async fn issue_of(h: &Harness, event_id: &str) -> String {
    h.event(event_id).await["issue_id"].as_str().unwrap_or_else(|| panic!("event {event_id} has no issue")).to_string()
}

async fn set_version(h: &Harness, version: i32) -> Value {
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/grouping"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "version": version, "reason": format!("e2e: to v{version}") }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}

async fn alert_rules(h: &Harness, url: &str) {
    for trigger in ["new_issue", "regression"] {
        let res = h
            .http
            .post(h.url("/api/v1/projects/app/alert-rules"))
            .bearer_auth(&h.a.admin_key)
            .json(&json!({ "name": trigger, "trigger": trigger, "webhook_url": url, "min_level": "debug" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    }
}

async fn triggers(seen: &tokio::sync::Mutex<Vec<(String, String)>>) -> Vec<(String, String)> {
    seen.lock()
        .await
        .iter()
        .map(|(_, body)| {
            let p: Value = serde_json::from_str(body).unwrap();
            (p["trigger"].as_str().unwrap().to_string(), p["issue"]["id"].as_str().unwrap_or_default().to_string())
        })
        .collect()
}

#[tokio::test]
async fn v1_issues_continue_or_split_under_v2_without_a_second_new_issue_alert() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    alert_rules(&h, &url).await;

    // A fresh project starts at v2; this one is put back to v1 to have v1 issues.
    let fresh = h.get("/settings/grouping").await;
    assert_eq!((fresh["data"]["version"].as_i64(), fresh["data"]["history"].as_array().map(Vec::len)), (Some(2), Some(0)));
    set_version(&h, 1).await;

    // ---- v1: the three Postgres failures are one issue; two errors of one function another.
    let t1 = ingest_one(&h, recorded("db.timeout")).await;
    let u1 = ingest_one(&h, recorded("db.unique")).await;
    let l1 = ingest_one(&h, recorded("db.lost")).await;
    let p = issue_of(&h, &t1).await;
    assert_eq!((issue_of(&h, &u1).await, issue_of(&h, &l1).await), (p.clone(), p.clone()), "v1 merges them (the finding)");
    let o1 = ingest_one(&h, (named("Offer limit reached", "api@1"), json!({}))).await;
    let q = issue_of(&h, &o1).await;
    assert_ne!(q, p);
    assert_eq!(triggers(&seen).await, [("new_issue".to_string(), p.clone()), ("new_issue".to_string(), q.clone())]);

    // ---- switch to v2: history kept, newest wins.
    let switched = set_version(&h, 2).await;
    let versions: Vec<i64> = switched["data"]["history"].as_array().unwrap().iter().map(|r| r["version"].as_i64().unwrap()).collect();
    assert_eq!((switched["data"]["version"].as_i64(), versions), (Some(2), vec![1, 2]));

    // The failure the v1 issue was opened by continues it; the others split out of it.
    let t2 = ingest_one(&h, recorded("db.timeout")).await;
    let u2 = ingest_one(&h, recorded("db.unique")).await;
    let l2 = ingest_one(&h, recorded("db.lost")).await;
    let u3 = ingest_one(&h, recorded("db.unique")).await;
    assert_eq!(issue_of(&h, &t2).await, p, "the timeout opened the v1 issue: it continues there");
    let (s_unique, s_lost) = (issue_of(&h, &u2).await, issue_of(&h, &l2).await);
    assert!(s_unique != p && s_lost != p && s_unique != s_lost, "unique violation and lost connection are issues of their own");
    assert_eq!(issue_of(&h, &u3).await, s_unique, "and stay one issue each");
    // The named function: its first failure continues, a second failure splits.
    let o2 = ingest_one(&h, (named("Offer limit reached", "api@1"), json!({}))).await;
    let x2 = ingest_one(&h, (named("Payment provider unavailable", "api@1"), json!({}))).await;
    assert_eq!(issue_of(&h, &o2).await, q);
    let s_payment = issue_of(&h, &x2).await;
    assert_ne!(s_payment, q);

    // No second "new issue" for anything the v1 issues already announced.
    assert_eq!(triggers(&seen).await.len(), 2, "{:?}", triggers(&seen).await);

    // Lineage both ways in the issue API (what the dashboard and MCP read).
    let split = h.get(&format!("/issues/{s_unique}")).await["data"].clone();
    assert_eq!(split["predecessor"]["id"].as_str(), Some(p.as_str()));
    assert_eq!(split["predecessor"]["grouping_version"], 1);
    assert_eq!(split["grouping_version"], 2);
    assert_eq!(split["state"], "new");
    let old = h.get(&format!("/issues/{p}")).await["data"].clone();
    let successors: Vec<&str> = old["successors"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(successors.len(), 2);
    assert!(successors.contains(&s_unique.as_str()) && successors.contains(&s_lost.as_str()));
    assert_eq!(old["occurrence_count"], 4);
    let versions: Vec<i64> = old["fingerprints"].as_array().unwrap().iter().map(|f| f["grouping_version"].as_i64().unwrap()).collect();
    assert_eq!(versions, [1, 2], "the v1 issue answers to its v1 and its v2 fingerprint");

    // Events keep the version they were grouped with, also when processed again.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    argus_storage_postgres::errors::enqueue_reprocess_all(&mut tx, h.a.tenant_id, h.a.project_id, None).await.unwrap();
    tx.commit().await.unwrap();
    h.drain().await;
    for (event, issue, version) in [(&u1, &p, 1), (&l1, &p, 1), (&u2, &s_unique, 2), (&t2, &p, 2)] {
        assert_eq!(&issue_of(&h, event).await, issue, "reprocessing moved {event}");
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let v: Option<i32> = sqlx::query_scalar("SELECT grouping_version FROM error_events WHERE event_id = $1")
            .bind(Uuid::parse_str(event).unwrap())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(v, Some(version));
    }
    assert_eq!(h.get(&format!("/issues/{p}")).await["data"]["occurrence_count"], 4);
    assert_eq!(triggers(&seen).await.len(), 2, "reprocessing announces nothing");
}

#[tokio::test]
async fn a_recurrence_of_a_resolved_v1_issue_is_one_regression_on_both() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    alert_rules(&h, &url).await;
    set_version(&h, 1).await;
    let t1 = ingest_one(&h, recorded("db.timeout")).await;
    ingest_one(&h, recorded("db.unique")).await;
    let p = issue_of(&h, &t1).await;
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{p}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    set_version(&h, 2).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // The unique violation comes back after the fix: under v1 it would have regressed the
    // issue; under v2 it splits out of it — as a regression, and the fix's issue learns of it.
    let u2 = ingest_one(&h, recorded("db.unique")).await;
    let s = issue_of(&h, &u2).await;
    assert_ne!(s, p);
    let split = h.get(&format!("/issues/{s}")).await["data"].clone();
    assert_eq!((split["state"].as_str(), split["predecessor"]["id"].as_str()), (Some("regressed"), Some(p.as_str())));
    assert_eq!(h.get(&format!("/issues/{p}")).await["data"]["state"], "regressed", "the resolved v1 issue sees its recurrence");
    let got = triggers(&seen).await;
    assert_eq!(got, [("new_issue".to_string(), p.clone()), ("regression".to_string(), s.clone())], "one regression, no new issue");
    let body: Value = serde_json::from_str(&seen.lock().await[1].1).unwrap();
    assert!(body.to_string().contains(&p), "the regression names the issue it was split from: {body}");
}

#[tokio::test]
async fn custom_fingerprints_stackless_errors_and_engine_errors_keep_their_issue_across_the_switch() {
    let h = Harness::start().await;
    set_version(&h, 1).await;
    let mut keyed = named("amount 1250 vs 1300", "api@1");
    keyed["fingerprint"] = json!(["payment-invariant"]);
    let stackless = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "platform": "node", "error_code": "OFFER_LIMIT",
                            "attributes": { "route": "offer.submit" }, "exception": { "values": [{ "type": "TRPCError", "message": "limit reached" }] } });
    let (report, defaults) = recorded("report.build");
    let before = [
        issue_of(&h, &ingest_one(&h, (keyed.clone(), json!({}))).await).await,
        issue_of(&h, &ingest_one(&h, (stackless.clone(), json!({}))).await).await,
        issue_of(&h, &ingest_one(&h, (report.clone(), defaults.clone())).await).await,
    ];
    set_version(&h, 2).await;
    for (i, mut e) in [(0, keyed), (1, stackless)] {
        e["event_id"] = json!(Uuid::now_v7());
        assert_eq!(issue_of(&h, &ingest_one(&h, (e, json!({}))).await).await, before[i]);
    }
    // report.build: TypeError from an anonymous handler — v2 adds the code and the procedure,
    // the v1 issue was about exactly this failure, so it continues.
    let (mut again, d) = (report, defaults);
    again["event_id"] = json!(Uuid::now_v7());
    assert_eq!(issue_of(&h, &ingest_one(&h, (again, d)).await).await, before[2]);
    assert_eq!(h.count("SELECT count(*) FROM issues WHERE predecessor_id IS NOT NULL").await, 0);
}

fn admin_url() -> String {
    std::env::var("ARGUS_TEST_PG").unwrap_or_else(|_| "postgres://postgres@127.0.0.1:54329/postgres".into())
}

/// The migration gives a project with (v1) issues version 1 and leaves one without issues on the
/// default: production starts at v2, staging keeps v1 until switched.
#[tokio::test]
async fn existing_projects_with_issues_stay_on_v1_after_the_migration() {
    // The harness creates the cluster's roles once; migrating a second database at the same
    // moment as another test would race on CREATE ROLE.
    let _h = Harness::start().await;
    let admin = admin_url();
    let name = format!("argus_g_{}", Uuid::new_v4().simple());
    let mut conn = PgConnection::connect(&admin).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut conn).await.unwrap();
    let url = format!("{}/{name}", admin.rsplit_once('/').unwrap().0);
    migrate::run_only(&url, |v| v < 29).await.unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    let (tenant, busy, empty) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO tenants (id, name) VALUES ($1, 't')").bind(tenant).execute(&mut db).await.unwrap();
    for (id, slug) in [(busy, "busy"), (empty, "empty")] {
        sqlx::query("INSERT INTO projects (id, tenant_id, slug, name) VALUES ($1, $2, $3, $3)")
            .bind(id)
            .bind(tenant)
            .bind(slug)
            .execute(&mut db)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO issues (id, tenant_id, project_id, short_id, title, grouping_version, first_seen_at, last_seen_at, first_occurred_at, last_occurred_at)
         VALUES ($1, $2, $3, 1, 'x', 1, now(), now(), now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(busy)
    .execute(&mut db)
    .await
    .unwrap();
    // The ones after 0028, in order; later migrations follow them.
    let applied = migrate::run(&url).await.unwrap();
    assert_eq!(applied[..2], ["0029_grouping_versions", "0030_issue_priority"], "{applied:?}");
    let rows = sqlx::query("SELECT project_id, version, set_by FROM project_grouping_versions").fetch_all(&mut db).await.unwrap();
    let got: Vec<(Uuid, i32, String)> = rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    assert_eq!(got, [(busy, 1, "migration 0029".to_string())]);
    drop(db);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)"))).execute(&mut conn).await.unwrap();
}

async fn flood_cap(h: &Harness, new_issues_per_hour: u32) {
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/ingest"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "flood": { "new_issues_per_hour": new_issues_per_hour } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
}

/// Flood caps (docs/adr/0034 §1) and splits (docs/adr/0035): a split is a new issue and takes a
/// unit of the hour like any other — a switch on a busy project does not open issues without
/// bound — and is held over the cap; but a held split alone never sends the hour's `flood` alert
/// (under v1 the event would have joined its issue and opened nothing). A continuation takes no
/// unit. A held split keeps its grouping version and joins the issue its fingerprint opens later.
#[tokio::test]
async fn a_split_takes_a_flood_unit_but_alone_never_sends_the_flood_alert() {
    let h = Harness::start().await;
    let (url, _seen) = webhook_receiver(200).await;
    alert_rules(&h, &url).await;
    // The hour's one flood alert (delivered to every matching rule) is recorded on its window.
    let flood_alerts = "SELECT count(*) FROM flood_windows WHERE subject_id = '' AND alerted_at IS NOT NULL";
    set_version(&h, 1).await;
    let t1 = ingest_one(&h, recorded("db.timeout")).await;
    let p = issue_of(&h, &t1).await;
    flood_cap(&h, 1).await; // the hour's one new issue is P
    set_version(&h, 2).await;

    // The unique violation would be a split: over the cap it is held, quietly.
    let u2 = ingest_one(&h, recorded("db.unique")).await;
    assert!(h.event(&u2).await["issue_id"].is_null(), "held: no issue");
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let (window, version): (Option<chrono::DateTime<chrono::Utc>>, Option<i32>) =
        sqlx::query_as("SELECT flood_window, grouping_version FROM error_events WHERE event_id = $1")
            .bind(Uuid::parse_str(&u2).unwrap())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    drop(tx);
    assert!(window.is_some());
    assert_eq!(version, Some(2), "held with the version it was grouped with");
    assert_eq!(h.count(flood_alerts).await, 0, "a version switch alone is not a flood");
    assert_eq!(
        h.count("SELECT count(*) FROM flood_windows WHERE subject_id = '' AND issues_tripped_at IS NOT NULL").await,
        1,
        "but the hour is recorded as tripped"
    );

    // The continuation of P opens nothing: no unit, not held.
    let t2 = ingest_one(&h, recorded("db.timeout")).await;
    assert_eq!(issue_of(&h, &t2).await, p);

    // A failure new under both versions, held in the same hour: that is a flood, alerted once.
    let fresh = ingest_one(&h, (named("Payment provider unavailable", "api@1"), json!({}))).await;
    assert!(h.event(&fresh).await["issue_id"].is_null());
    assert_eq!(h.count(flood_alerts).await, 1);
    assert!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'flood'").await >= 1);

    // Room again: the split opens (no new-issue alert) and the held one joins it.
    flood_cap(&h, 5).await;
    let u3 = ingest_one(&h, recorded("db.unique")).await;
    while h.drain().await != Default::default() {}
    let s = issue_of(&h, &u3).await;
    assert_eq!(issue_of(&h, &u2).await, s, "the held split joined the issue its fingerprint opened");
    let split = h.get(&format!("/issues/{s}")).await["data"].clone();
    assert_eq!((split["predecessor"]["id"].as_str(), split["occurrence_count"].as_i64()), (Some(p.as_str()), Some(2)));
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'new_issue'").await, 1, "only P was announced");
    assert_eq!(h.count(flood_alerts).await, 1);
}
