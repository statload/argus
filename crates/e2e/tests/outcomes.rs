//! Outcome expectations (docs/adr/0039): real ingest, worker and Postgres under RLS.
//!
//! Time cannot be faked for the sweeper (it uses the server clock), so tests move an instance's
//! deadline into the past and make the sweeper due instead of waiting (the monitors pattern).

use argus_e2e::{Harness, fixtures, now_iso, webhook_receiver};
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use uuid::Uuid;

fn signal(side: &str, name: &str, key: &str, extra: Value, ctx: Value) -> Value {
    let mut attrs = json!({ "outcome": name, "outcome_event": side, "key": key });
    for (k, v) in extra.as_object().unwrap() {
        attrs[k] = v.clone();
    }
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "argus.outcome", "occurred_at": now_iso(),
                        "platform": "node", "environment": "production", "release": "shop@1.0.0", "attributes": attrs });
    for (k, v) in ctx.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn expect(name: &str, key: &str, within_ms: i64, extra: Value) -> Value {
    let mut x = json!({ "within_ms": within_ms });
    for (k, v) in extra.as_object().unwrap() {
        x[k] = v.clone();
    }
    signal("expect", name, key, x, json!({}))
}

fn fulfil(name: &str, key: &str, extra: Value) -> Value {
    signal("fulfil", name, key, extra, json!({}))
}

async fn ingest(h: &Harness, events: Vec<Value>) {
    let body = h.ingest(events, json!({})).await;
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    h.drain().await;
}

/// Statement inside tenant A (RLS applies), committed.
async fn exec(h: &Harness, sql: &str) -> u64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let n = sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).execute(&mut *tx).await.unwrap().rows_affected();
    tx.commit().await.unwrap();
    n
}

/// Every pending expectation's deadline passed; the sweeper runs now.
async fn deadline_passes(h: &Harness) {
    exec(
        h,
        "UPDATE outcome_instances SET deadline_at = now() - interval '1 second', expected_at = expected_at - interval '10 minutes' WHERE verdict = 'pending'",
    )
    .await;
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'sweep_outcomes'").execute(h.db.pool()).await.unwrap();
    h.drain().await;
}

async fn instance(h: &Harness, name: &str) -> Vec<Value> {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let rows = sqlx::query(
        "SELECT verdict, first_verdict, duplicates, conflicting, key_text, key_digest, path, loss, result_check, issue_id FROM outcome_instances WHERE name = $1 ORDER BY created_at",
    )
    .bind(name)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows.iter()
        .map(|r| {
            json!({ "verdict": r.get::<String, _>("verdict"), "first_verdict": r.get::<Option<String>, _>("first_verdict"),
                    "duplicates": r.get::<i32, _>("duplicates"), "conflicting": r.get::<i32, _>("conflicting"),
                    "key_text": r.get::<Option<String>, _>("key_text"), "key_digest": r.get::<String, _>("key_digest"),
                    "path": r.get::<Option<Value>, _>("path"), "loss": r.get::<Option<Value>, _>("loss"),
                    "check": r.get::<Option<Value>, _>("result_check"), "issue_id": r.get::<Option<Uuid>, _>("issue_id") })
        })
        .collect()
}

async fn outcome(h: &Harness, name: &str) -> Value {
    h.get(&format!("/outcomes/{name}?hours=24")).await["data"]["expectation"].clone()
}

#[tokio::test]
async fn one_verdict_per_expectation_whatever_the_order_and_the_repeats() {
    let h = Harness::start().await;
    // Healthy: expect then fulfil, the amount matches (text on one side, a number on the other).
    ingest(
        &h,
        vec![expect("order.paid", "ord_1", 120_000, json!({ "values": { "amount": "120.50", "currency": "TRY" }, "states": ["paid"], "critical": true }))],
    )
    .await;
    ingest(&h, vec![fulfil("order.paid", "ord_1", json!({ "values": { "amount": 120.5, "currency": "TRY" }, "state": "paid" }))]).await;
    // Out of order: the fulfilment arrives first and waits for its expectation.
    ingest(&h, vec![fulfil("order.paid", "ord_2", json!({ "values": { "amount": 10 }, "state": "paid" }))]).await;
    assert_eq!(instance(&h, "order.paid").await[1]["verdict"], "orphan");
    ingest(&h, vec![expect("order.paid", "ord_2", 120_000, json!({ "values": { "amount": 10 }, "states": ["paid"] }))]).await;
    // Duplicate callback: the same expectation twice, then the fulfilment twice.
    let dup = expect("order.paid", "ord_3", 120_000, json!({}));
    let mut dup2 = dup.clone();
    dup2["event_id"] = json!(Uuid::now_v7());
    ingest(&h, vec![dup]).await;
    ingest(&h, vec![dup2]).await;
    ingest(&h, vec![fulfil("order.paid", "ord_3", json!({}))]).await;
    ingest(&h, vec![fulfil("order.paid", "ord_3", json!({}))]).await;
    // A retried batch (the same event ids): stored once, applied once.
    let again = fulfil("order.paid", "ord_1", json!({ "values": { "amount": 99 } }));
    ingest(&h, vec![again.clone()]).await;
    let body = h.ingest(vec![again], json!({})).await;
    assert_eq!(body["results"][0]["status"], "duplicate", "{body}");
    h.drain().await;

    let rows = instance(&h, "order.paid").await;
    let verdicts: Vec<&str> = rows.iter().map(|r| r["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["met", "met", "met"], "{rows:?}");
    // ord_1: one later conflicting fulfilment counted, never a second verdict.
    assert_eq!((rows[0]["duplicates"].as_i64(), rows[0]["conflicting"].as_i64()), (Some(1), Some(1)));
    assert_eq!(rows[2]["duplicates"], 2);
    // Neither the key nor a value is stored.
    assert!(rows.iter().all(|r| r["key_text"].is_null()));
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let stored: String =
        sqlx::query_scalar("SELECT string_agg(payload::text, ' ') FROM events WHERE name = 'argus.outcome'").fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(!stored.contains("ord_1") && !stored.contains("120.5"), "{stored}");

    let o = outcome(&h, "order.paid").await;
    assert_eq!((o["counts"]["expected"].as_i64(), o["counts"]["met"].as_i64(), o["counts"]["duplicates"].as_i64()), (Some(3), Some(3), Some(3)), "{o}");
    assert_eq!((o["critical"].as_bool(), o["health"].as_str(), o["source"].as_str()), (Some(true), Some("ok"), Some("sdk")));
}

#[tokio::test]
async fn an_unmet_expectation_opens_one_issue_with_the_path_and_a_late_fulfilment_flips_it() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    for (name, trigger) in [("new", "new_issue"), ("outcomes", "outcome")] {
        let res = h
            .http
            .post(h.url("/api/v1/projects/app/alert-rules"))
            .bearer_auth(&h.a.admin_key)
            .json(&json!({ "name": name, "trigger": trigger, "webhook_url": url }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    }
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    // Learned fulfilling side: an earlier instance was fulfilled inside the order job.
    ingest(&h, vec![expect("order.paid", "ord_0", 120_000, json!({}))]).await;
    let mut f = fulfil("order.paid", "ord_0", json!({ "queue_namespace": "bull:orders", "job_name": "process" }));
    f["platform"] = json!("node");
    ingest(&h, vec![f]).await;
    // 1) The worker ran and completed but wrote nothing: a consumer span in the trace, no fulfilment.
    let mut e1 = expect("order.paid", "ord_1", 120_000, json!({}));
    e1["trace_id"] = json!(trace);
    e1["subject_id"] = json!("user-1");
    let span = json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "bullmq.orders.process", "occurred_at": now_iso(), "platform": "node",
                       "environment": "production", "release": "shop@1.0.0", "trace_id": trace, "span_id": "00f067aa0ba902b7",
                       "span": { "kind": "consumer", "status": "ok" }, "attributes": { "route": "orders/process" } });
    // 2) Nothing in its trace, and the order job ran for others: most likely never enqueued.
    let mut e2 = expect("order.paid", "ord_2", 120_000, json!({}));
    e2["trace_id"] = json!("aaf92f3577b34da6a3ce929d0e0e4736");
    e2["subject_id"] = json!("user-2");
    // Two batches: rows are read back in created_at order, and one batch is one transaction
    // (one created_at for both, so their order would be left to chance).
    ingest(&h, vec![e1, span]).await;
    ingest(&h, vec![e2]).await;
    deadline_passes(&h).await;
    let rows = instance(&h, "order.paid").await;
    assert_eq!((rows[1]["verdict"].as_str(), rows[2]["verdict"].as_str()), (Some("unmet"), Some("unmet")), "{rows:?}");
    assert_eq!(rows[1]["path"]["kind"], "completed_without_fulfilment", "{}", rows[1]["path"]);
    assert_eq!(rows[2]["path"]["kind"], "never_enqueued_likely", "{}", rows[2]["path"]);
    // One issue for both (per expectation and mode, not per key), two occurrences, two people.
    assert_eq!(rows[1]["issue_id"], rows[2]["issue_id"]);
    let issue_id = rows[1]["issue_id"].as_str().unwrap().to_string();
    let issue = h.get(&format!("/issues/{issue_id}")).await["data"].clone();
    assert_eq!((issue["error_type"].as_str(), issue["culprit"].as_str()), (Some("OutcomeUnmet"), Some("order.paid")), "{issue}");
    let io = h.get(&format!("/issues/{issue_id}/outcome")).await["data"].clone();
    assert_eq!((io["mode"].as_str(), io["totals"]["instances"].as_i64(), io["totals"]["subjects"].as_i64()), (Some("unmet"), Some(2), Some(2)), "{io}");
    // Alerts: a new issue and the incident, once each, not per instance.
    let triggers: Vec<String> =
        seen.lock().await.iter().map(|(_, b)| serde_json::from_str::<Value>(b).unwrap()["trigger"].as_str().unwrap().to_string()).collect();
    assert_eq!(triggers.iter().filter(|t| *t == "new_issue").count(), 1, "{triggers:?}");
    assert_eq!(triggers.iter().filter(|t| *t == "outcome").count(), 1, "{triggers:?}");

    // The worker recovers and fulfils ord_2 late: the verdict flips to `late`, the counters move.
    ingest(&h, vec![fulfil("order.paid", "ord_2", json!({}))]).await;
    let rows = instance(&h, "order.paid").await;
    assert_eq!((rows[2]["verdict"].as_str(), rows[2]["first_verdict"].as_str()), (Some("late"), Some("unmet")), "{rows:?}");
    let o = outcome(&h, "order.paid").await;
    assert_eq!((o["counts"]["unmet"].as_i64(), o["counts"]["late"].as_i64(), o["counts"]["met"].as_i64()), (Some(1), Some(1), Some(1)), "{o}");
    let io = h.get(&format!("/issues/{issue_id}/outcome")).await["data"].clone();
    assert_eq!(io["totals"]["late_after_all"], 1, "{io}");
    assert!(io["summary"].as_str().unwrap().contains("arrived after the deadline"), "{io}");
    // The outcomes page lists it failing, with its issue.
    let list = h.get("/outcomes").await;
    let e = &list["data"]["expectations"][0];
    assert_eq!((e["name"].as_str(), e["health"].as_str(), e["issues"][0]["mode"].as_str()), (Some("order.paid"), Some("failing"), Some("unmet")), "{list}");
}

#[tokio::test]
async fn a_wrong_value_or_state_is_wrong_and_lost_telemetry_is_unknown() {
    let h = Harness::start().await;
    ingest(&h, vec![expect("invoice.issued", "inv_1", 600_000, json!({ "values": { "total": 1180 }, "states": ["issued"] }))]).await;
    ingest(&h, vec![fulfil("invoice.issued", "inv_1", json!({ "values": { "total": 1000 }, "state": "issued" }))]).await;
    ingest(&h, vec![expect("invoice.issued", "inv_2", 600_000, json!({ "states": ["issued"] }))]).await;
    ingest(&h, vec![fulfil("invoice.issued", "inv_2", json!({ "state": "draft" }))]).await;
    let rows = instance(&h, "invoice.issued").await;
    assert_eq!((rows[0]["verdict"].as_str(), rows[1]["verdict"].as_str()), (Some("wrong"), Some("wrong")), "{rows:?}");
    assert_eq!(rows[0]["check"]["mismatched"], json!(["total"]));
    assert_eq!(rows[1]["check"]["state_not_allowed"], "draft");
    let issue = h.get(&format!("/issues/{}", rows[0]["issue_id"].as_str().unwrap())).await["data"].clone();
    assert_eq!(issue["error_type"], "OutcomeWrong", "{issue}");

    // The fulfilling side (node) learned from a met instance, then its SDK reports drops while
    // inv_3 waited: no fulfilment, but it may have been lost — unknown, not unmet, no issue.
    ingest(&h, vec![expect("invoice.issued", "inv_ok", 600_000, json!({}))]).await;
    ingest(&h, vec![fulfil("invoice.issued", "inv_ok", json!({ "state": "issued" }))]).await;
    let runtime = Uuid::now_v7();
    let health = |dropped: Value| {
        json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "sdk.health", "occurred_at": now_iso(), "platform": "node",
                "environment": "production", "runtime_id": runtime, "attributes": { "queue_depth": 0, "dropped": dropped } })
    };
    ingest(&h, vec![health(json!({}))]).await;
    ingest(&h, vec![expect("invoice.issued", "inv_3", 600_000, json!({}))]).await;
    ingest(&h, vec![health(json!({ "overflow_normal": 4 }))]).await;
    deadline_passes(&h).await;
    let rows = instance(&h, "invoice.issued").await;
    let inv3 = rows.last().unwrap();
    assert_eq!(inv3["verdict"], "unknown", "{rows:?}");
    assert!(inv3["issue_id"].is_null());
    assert_eq!(inv3["loss"]["sdk_dropped"]["overflow_normal"], 4, "{}", inv3["loss"]);
    let o = outcome(&h, "invoice.issued").await;
    assert_eq!((o["counts"]["unknown"].as_i64(), o["counts"]["wrong"].as_i64(), o["counts"]["unmet"].as_i64()), (Some(1), Some(2), Some(0)), "{o}");
    let list = h.get("/outcomes").await;
    assert!(list["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("unknown")), "{list}");
}

#[tokio::test]
async fn a_rule_over_existing_events_needs_no_app_code_and_keys_never_leave_as_text() {
    let h = Harness::start().await;
    let rule = json!({ "rule": {
        "trigger": { "kind": "domain", "name": "payment.capture.completed", "key": "order_id" },
        "fulfil": { "kind": "domain", "name": "order.status.changed", "key": "order_id", "where": { "to": "paid" } },
        "within_seconds": 120,
        "compare": [{ "trigger": "amount", "fulfil": "total", "field": "amount" }],
        "critical": true
    } });
    let res = h.http.put(h.url("/api/v1/projects/app/outcomes/order.paid.rule")).bearer_auth(&h.a.admin_key).json(&rule).send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    // A read key cannot change rules.
    let res = h.http.put(h.url("/api/v1/projects/app/outcomes/x")).bearer_auth(&h.a.read_key).json(&rule).send().await.unwrap();
    assert_eq!(res.status(), 403);
    let domain = |name: &str, attrs: Value| {
        json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": name, "occurred_at": now_iso(), "platform": "node", "outcome": "ok",
                "environment": "production", "release": "shop@1.0.0", "attributes": attrs })
    };
    ingest(&h, vec![domain("payment.capture.completed", json!({ "order_id": "o-1", "amount": "50.00" }))]).await;
    ingest(&h, vec![domain("order.status.changed", json!({ "order_id": "o-1", "to": "paid", "total": 50 }))]).await;
    ingest(&h, vec![domain("payment.capture.completed", json!({ "order_id": "o-2", "amount": "70.00" }))]).await;
    ingest(&h, vec![domain("order.status.changed", json!({ "order_id": "o-2", "to": "paid", "total": 75 }))]).await;
    // A key the scrubber rewrites (a phone number) is not a key: counted, not tracked.
    ingest(&h, vec![domain("payment.capture.completed", json!({ "order_id": "+90 555 123 45 67", "amount": "1" }))]).await;
    let rows = instance(&h, "order.paid.rule").await;
    let verdicts: Vec<&str> = rows.iter().map(|r| r["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["met", "wrong"], "{rows:?}");
    let o = outcome(&h, "order.paid.rule").await;
    assert_eq!((o["source"].as_str(), o["untracked_events"].as_i64(), o["critical"].as_bool()), (Some("rule"), Some(1), Some(true)), "{o}");
    // Disabling stops tracking new instances.
    let res =
        h.http.put(h.url("/api/v1/projects/app/outcomes/order.paid.rule")).bearer_auth(&h.a.admin_key).json(&json!({ "enabled": false })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    argus_storage_postgres::outcomes::forget_rules(h.a.project_id);
    ingest(&h, vec![domain("payment.capture.completed", json!({ "order_id": "o-3", "amount": "1" }))]).await;
    assert_eq!(instance(&h, "order.paid.rule").await.len(), 2);
}

#[tokio::test]
async fn a_resolved_outcome_issue_is_verified_only_by_met_expectations() {
    let h = Harness::start().await;
    for i in 0..3 {
        ingest(&h, vec![expect("refund.settled", &format!("r{i}"), 60_000, json!({}))]).await;
    }
    for i in 3..13 {
        ingest(&h, vec![expect("refund.settled", &format!("r{i}"), 60_000, json!({}))]).await;
        ingest(&h, vec![fulfil("refund.settled", &format!("r{i}"), json!({}))]).await;
    }
    deadline_passes(&h).await;
    let rows = instance(&h, "refund.settled").await;
    let issue_id = rows[0]["issue_id"].as_str().unwrap().to_string();
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{issue_id}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved" }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    let fix = h.get(&format!("/issues/{issue_id}/fix-verification")).await["data"].clone();
    // 3 failures in 13: required max(30, ⌈3 ÷ 3/13⌉ = 13) = 30 settled instances.
    assert_eq!((fix["state"].as_str(), fix["relevant_traffic"]["required_instances"].as_i64()), (Some("awaiting_traffic"), Some(30)), "{fix}");
    for i in 100..130 {
        ingest(&h, vec![expect("refund.settled", &format!("r{i}"), 60_000, json!({}))]).await;
        ingest(&h, vec![fulfil("refund.settled", &format!("r{i}"), json!({}))]).await;
    }
    let fix = h.get(&format!("/issues/{issue_id}/fix-verification")).await["data"].clone();
    assert_eq!(fix["state"], "verified", "{fix}");
    // One more unmet reopens it: recurred.
    ingest(&h, vec![expect("refund.settled", "r-again", 60_000, json!({}))]).await;
    deadline_passes(&h).await;
    let fix = h.get(&format!("/issues/{issue_id}/fix-verification")).await["data"].clone();
    assert_eq!(fix["state"], "recurred", "{fix}");
}

fn in_release(mut e: Value, release: &str, subject: Option<String>) -> Value {
    e["release"] = json!(release);
    if let Some(s) = subject {
        e["subject_id"] = json!(s);
    }
    e
}

#[tokio::test]
async fn a_release_that_raises_the_unmet_rate_is_regressed_and_a_critical_unmet_ranks_urgent() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "regressions", "trigger": "regression", "webhook_url": url }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // shop@1.0.0: 40 expectations, all met.
    let mut batch = Vec::new();
    for i in 0..40 {
        batch.push(in_release(expect("payout.paid", &format!("a{i}"), 60_000, json!({ "critical": true })), "shop@1.0.0", None));
        batch.push(in_release(fulfil("payout.paid", &format!("a{i}"), json!({})), "shop@1.0.0", None));
    }
    ingest(&h, batch).await;
    // shop@1.1.0, in the same hours: 40 expectations of 40 people, half never fulfilled.
    let mut batch = Vec::new();
    for i in 0..40 {
        batch.push(in_release(expect("payout.paid", &format!("b{i}"), 60_000, json!({ "critical": true })), "shop@1.1.0", Some(format!("user-{i}"))));
        if i % 2 == 0 {
            batch.push(in_release(fulfil("payout.paid", &format!("b{i}"), json!({})), "shop@1.1.0", None));
        }
    }
    ingest(&h, batch).await;
    deadline_passes(&h).await;
    sqlx::query("UPDATE jobs SET run_at = now()").execute(h.db.pool()).await.unwrap();
    h.drain().await;

    let res = h.get("/releases/shop@1.1.0/regressions").await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!(scope["health"]["state"], "regressed", "{scope}");
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let verdict: String =
        sqlx::query_scalar("SELECT verdict FROM release_signals WHERE signal = 'outcome_unmet' AND key = 'payout.paid' AND release = 'shop@1.1.0'")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let issues: i64 = sqlx::query_scalar("SELECT count(*) FROM issues WHERE culprit = 'payout.paid'").fetch_one(&mut *tx).await.unwrap();
    let linked: bool = sqlx::query_scalar(
        "SELECT (SELECT issue_id FROM signal_issues WHERE signal = 'outcome_unmet' AND key = 'payout.paid') = (SELECT issue_id FROM outcome_issues WHERE name = 'payout.paid')",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(verdict, "regressed");
    // The rate's verdict joins the outcome issue: one issue, not two.
    assert_eq!((issues, linked), (1, true));
    let bodies: Vec<Value> = seen.lock().await.iter().map(|(_, b)| serde_json::from_str(b).unwrap()).collect();
    assert!(bodies.iter().any(|b| b["reason"] == "outcome_unmet_rate"), "{bodies:?}");
    // 20 people's critical payouts never settled: urgent, like a broken critical flow.
    let issue = h.get("/issues?limit=5").await["data"][0].clone();
    assert_eq!((issue["culprit"].as_str(), issue["priority"]["level"].as_str()), (Some("payout.paid"), Some("urgent")), "{issue}");
}

/// The batch `@getargus/node` itself sends (fixtures/wire-compat/node-outcomes.json, written by
/// packages/sdk-node/test/outcome.test.ts) is accepted whole and judged: one met, one wrong.
#[tokio::test]
async fn the_batch_the_node_sdk_sends_is_accepted_and_judged() {
    let h = Harness::start().await;
    let recorded: Value = serde_json::from_slice(&std::fs::read(fixtures().join("wire-compat/node-outcomes.json")).unwrap()).unwrap();
    let mut batch = recorded["batches"][0].clone();
    batch["batch_id"] = json!(Uuid::now_v7());
    batch["sent_at"] = json!(now_iso());
    for e in batch["events"].as_array_mut().unwrap() {
        e["event_id"] = json!(Uuid::now_v7());
        e["occurred_at"] = json!(now_iso());
    }
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&batch).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    h.drain().await;
    let rows = instance(&h, "order.paid").await;
    let verdicts: Vec<&str> = rows.iter().map(|r| r["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["met", "wrong"], "{rows:?}");
    assert_eq!(rows[1]["check"]["mismatched"], json!(["amount"]));
    let o = outcome(&h, "order.paid").await;
    assert_eq!((o["critical"].as_bool(), o["releases"][0]["release"].as_str()), (Some(true), Some("shop@2.0.0")), "{o}");
}
