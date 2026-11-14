//! What a release broke, who an issue affected, and whether a fix held (P3 D1/D2/D5,
//! docs/adr/0007). Everything is driven through real ingest and the worker: the verdicts asserted
//! here were computed and stored by the worker before the first read.

use argus_e2e::{Harness, Tenant, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::regressions::{self, Scope};
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use uuid::Uuid;

const R1: &str = "app@1.0.0";
const R2: &str = "app@1.1.0";
const R3: &str = "app@1.2.0";

/// Bulk traffic would trip the default per-project rate limit, which is not under test here.
async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn mobile(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "ios" })
}

/// Starts `n` sessions of a release and returns their ids.
async fn sessions(h: &Harness, key: &str, release: &str, n: usize) -> Vec<Uuid> {
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    for chunk in ids.chunks(150) {
        let events = chunk
            .iter()
            .map(|s| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": s }))
            .collect();
        let (status, body) = h.ingest_as(key, events, mobile(release)).await;
        assert_eq!(status, 200, "{body}");
    }
    ids
}

/// One error of the issue identified by `code`, optionally inside a session / for a subject.
fn error(code: &str, session: Option<Uuid>, subject: Option<&str>) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code,
                        "attributes": { "route": "checkout" },
                        "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } });
    if let Some(s) = session {
        e["session_id"] = json!(s);
    }
    if let Some(s) = subject {
        e["subject_id"] = json!(s);
    }
    e
}

/// The issue shows up once in each of the given sessions.
async fn errors_in(h: &Harness, release: &str, code: &str, in_sessions: &[Uuid]) {
    h.ingest(in_sessions.iter().map(|s| error(code, Some(*s), None)).collect(), mobile(release)).await;
}

async fn issue_id(h: &Harness, code: &str) -> String {
    let list = h.get(&format!("/issues?q={code}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {code}: {list}")).to_string()
}

async fn resolve(h: &Harness, issue: &str, in_release: Option<&str>) {
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{issue}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved", "resolved_in_release": in_release }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // Regression needs an occurrence strictly after the resolution.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

async fn regressions_of(h: &Harness, release: &str) -> Value {
    h.get(&format!("/releases/{release}/regressions")).await
}

fn titles(scope: &Value, verdict: &str) -> Vec<String> {
    let mut t: Vec<String> = scope[verdict].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap().to_string()).collect();
    t.sort();
    t
}

/// Rollup rows whose counters disagree with the occurrence ledger they summarize.
const ROLLUP_DRIFT: &str = "SELECT count(*) FROM release_issues ri
     CROSS JOIN LATERAL (
       SELECT count(*) AS occurrences, count(DISTINCT o.session_id) AS sessions FROM issue_occurrences o
       WHERE o.issue_id = ri.issue_id AND o.release = ri.release
         AND COALESCE(o.environment, '') = ri.environment AND COALESCE(o.platform, '') = ri.platform) ledger
     WHERE ri.occurrences <> ledger.occurrences OR ri.sessions <> ledger.sessions";

fn warned(envelope: &Value, needle: &str) -> bool {
    envelope["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(needle))
}

#[tokio::test]
async fn a_release_is_judged_as_its_events_arrive() {
    let h = start().await;

    // 1.0.0: 60 sessions. Two known issues.
    let s1 = sessions(&h, &h.a.ingest_key, R1, 60).await;
    errors_in(&h, R1, "STEADY", &s1[0..6]).await;
    errors_in(&h, R1, "FIXED", &s1[6..11]).await;
    h.drain().await;

    // The first release of a scope has nothing to be compared against — and says so.
    let first = regressions_of(&h, R1).await;
    let scope = &first["data"]["scopes"][0];
    assert_eq!((scope["environment"].as_str(), scope["platform"].as_str(), scope["status"].as_str()), (Some("production"), Some("ios"), Some("no_baseline")));
    assert_eq!(scope["volume"]["sessions"], 60);
    for verdict in ["introduced", "regressed", "escalated", "first_seen_unconfirmed"] {
        assert_eq!(scope[verdict], json!([]), "{verdict} in the first release");
    }
    assert!(warned(&first, "none of the 0 earlier release(s)"));

    // 1.1.0 starts reporting; FIXED is marked resolved in it.
    let s2 = sessions(&h, &h.a.ingest_key, R2, 40).await;
    h.drain().await;
    let fixed = issue_id(&h, "FIXED").await;
    resolve(&h, &fixed, Some(R2)).await;

    // 1.1.0 keeps STEADY at its old rate (10 %), brings FIXED back, and shows two new issues:
    // NEW in 4 of 40 sessions, RARE once.
    errors_in(&h, R2, "STEADY", &s2[0..4]).await;
    errors_in(&h, R2, "FIXED", &s2[4..5]).await;
    errors_in(&h, R2, "NEW", &s2[5..9]).await;
    errors_in(&h, R2, "RARE", &s2[9..10]).await;
    // A looping session is one affected session, however many errors it sends.
    errors_in(&h, R2, "NEW", &[s2[5], s2[5], s2[5]]).await;
    h.drain().await;

    // Nobody asked for a comparison: the verdicts are already stored.
    assert_eq!(h.count("SELECT count(*) FROM release_issues WHERE release = 'app@1.1.0' AND verdict = 'introduced'").await, 1);
    let res = regressions_of(&h, R2).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!((scope["status"].as_str(), scope["basis"].as_str(), scope["baseline_release"].as_str()), (Some("evaluated"), Some("sessions"), Some(R1)));
    assert_eq!(scope["volume"]["sessions"], 40);
    assert_eq!(scope["baseline_volume"]["sessions"], 60);
    assert_eq!(titles(scope, "introduced"), ["AppError: NEW failed"]);
    assert_eq!(titles(scope, "regressed"), ["AppError: FIXED failed"]);
    assert_eq!(titles(scope, "escalated"), Vec::<String>::new());
    assert_eq!(titles(scope, "first_seen_unconfirmed"), ["AppError: RARE failed"]);
    assert_eq!(
        scope["summary"]["counts"],
        json!({ "introduced": 1, "regressed": 1, "escalated": 0, "first_seen_unconfirmed": 1, "present_before": 1, "not_release_specific": 0, "not_evaluated": 0 })
    );

    // The evidence behind "introduced": 4 of 40 sessions, never in the 60 before → p = 0.4⁴.
    let new = &scope["introduced"][0];
    assert_eq!((new["occurrences"].as_i64(), new["sessions_affected"].as_i64()), (Some(7), Some(4)));
    assert_eq!(new["evidence"]["target"], json!({ "affected": 4, "exposure": 40 }));
    assert_eq!(new["evidence"]["baseline"], json!({ "release": R1, "affected": 0, "exposure": 60 }));
    assert!((new["evidence"]["p_value"].as_f64().unwrap() - 0.0256).abs() < 1e-9);
    assert_eq!(new["known_before_in_project"], false);
    // One sighting against 60 earlier sessions proves nothing: p = 0.4.
    assert!((scope["first_seen_unconfirmed"][0]["evidence"]["p_value"].as_f64().unwrap() - 0.4).abs() < 1e-9);
    assert!(warned(&res, "too little traffic to rule out"));
    // The regression links the fix it broke and the event that reopened the issue.
    let back = &scope["regressed"][0];
    assert_eq!((back["state"].as_str(), back["regression"]["fixed_in_release"].as_str()), (Some("regressed"), Some(R2)));
    let reopened_by = back["regression"]["event_id"].as_str().unwrap();
    let refs: Vec<&str> = res["evidence_refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
    assert!(refs.contains(&format!("event:{reopened_by}").as_str()) && refs.contains(&format!("issue:{fixed}").as_str()));
    assert_eq!(res["coverage"]["thresholds"]["min_sessions"], 30);
    // Impact of what the release broke (NEW + FIXED): 5 sessions, nobody identified.
    assert_eq!((res["data"]["impact"]["sessions"].as_i64(), res["data"]["impact"]["subjects"].as_i64()), (Some(5), Some(0)));
    assert_eq!(res["coverage"]["impact"]["subjects"], "lower_bound");

    // The same verdicts from the other side: the release list and the issue itself.
    let list = h.get("/releases").await;
    let entry = list["data"].as_array().unwrap().iter().find(|r| r["release"] == R2).unwrap();
    assert_eq!(entry["regressions"][0]["counts"]["introduced"], 1);
    let new_id = issue_id(&h, "NEW").await;
    let detail = h.get(&format!("/issues/{new_id}")).await;
    assert_eq!(
        (detail["data"]["release_verdicts"][0]["verdict"].as_str(), detail["data"]["release_verdicts"][0]["release"].as_str()),
        (Some("introduced"), Some(R2))
    );
    // Scope filters; an unknown release is a 404, not an empty success.
    assert_eq!(h.get(&format!("/releases/{R2}/regressions?platform=ios&environment=production")).await["data"]["scopes"].as_array().unwrap().len(), 1);
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/releases/{R2}/regressions?platform=android")).await.0, 404);
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/releases/app@9.9.9/regressions").await.0, 404);

    // Re-evaluating the same data changes nothing.
    let before = h.count("SELECT count(*) FROM release_issues WHERE verdict_at IS NOT NULL").await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let scope_key = Scope { environment: "production", platform: "ios", release: R2 };
    let again = regressions::evaluate(&mut tx, h.a.tenant_id, h.a.project_id, &scope_key).await.unwrap().unwrap();
    assert_eq!((again.status, again.verdicts_changed, again.alerts), ("evaluated", 0, 0));
    // Evaluation is debounced by a flag on the release: one queued job, however many events ask.
    assert!(regressions::request_evaluation(&mut tx, h.a.tenant_id, h.a.project_id, &scope_key, 60.0).await.unwrap());
    assert!(!regressions::request_evaluation(&mut tx, h.a.tenant_id, h.a.project_id, &scope_key, 60.0).await.unwrap());
    regressions::begin_evaluation(&mut tx, h.a.project_id, &scope_key).await.unwrap();
    assert!(regressions::request_evaluation(&mut tx, h.a.tenant_id, h.a.project_id, &scope_key, 60.0).await.unwrap());
    tx.rollback().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM release_issues WHERE verdict_at IS NOT NULL").await, before);

    // A phone that was offline uploads NEW from the OLD build: the issue was there before 1.1.0
    // after all. 1.1.0 receives nothing, yet its verdict is withdrawn.
    errors_in(&h, R1, "NEW", &s1[20..21]).await;
    h.drain().await;
    let res = regressions_of(&h, R2).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!(titles(scope, "introduced"), Vec::<String>::new());
    assert_eq!(scope["summary"]["counts"]["present_before"], 2);
    assert_eq!(titles(scope, "regressed"), ["AppError: FIXED failed"], "a regression is a fact and stays");

    // The rollups the verdicts were computed from match the ledger row for row.
    assert_eq!(h.count(ROLLUP_DRIFT).await, 0);
    assert_eq!(h.count("SELECT sum(sessions)::bigint FROM release_scopes").await, 100);
    assert_eq!(h.count("SELECT sum(sessions)::bigint FROM release_scopes").await, h.count("SELECT count(*) FROM sessions").await);
}

#[tokio::test]
async fn no_verdict_below_the_minimum_volume() {
    let h = start().await;

    // The previous release never had enough traffic to be a baseline.
    sessions(&h, &h.a.ingest_key, R1, 5).await;
    let s2 = sessions(&h, &h.a.ingest_key, R2, 40).await;
    errors_in(&h, R2, "NEW", &s2[0..4]).await;
    h.drain().await;
    let res = regressions_of(&h, R2).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!((scope["status"].as_str(), scope["baseline_release"].as_str()), (Some("no_baseline"), None));
    assert_eq!((titles(scope, "introduced").len(), titles(scope, "first_seen_unconfirmed").len()), (0, 0));
    assert_eq!(scope["summary"]["counts"]["not_evaluated"], 1);
    assert!(warned(&res, "none of the 1 earlier release(s)"));

    // The old release catches up to 60 sessions; the next event of 1.1.0 re-evaluates it.
    sessions(&h, &h.a.ingest_key, R1, 55).await;
    sessions(&h, &h.a.ingest_key, R2, 1).await;
    h.drain().await;
    let scope = regressions_of(&h, R2).await["data"]["scopes"][0].clone();
    assert_eq!((scope["status"].as_str(), scope["baseline_release"].as_str()), (Some("evaluated"), Some(R1)));
    assert_eq!(titles(&scope, "introduced"), ["AppError: NEW failed"]);

    // A new release with ten sessions: a brand-new issue in five of them is still no verdict.
    let s3 = sessions(&h, &h.a.ingest_key, R3, 10).await;
    errors_in(&h, R3, "FRESH", &s3[0..5]).await;
    h.drain().await;
    let res = regressions_of(&h, R3).await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!(scope["status"], "insufficient_data");
    assert_eq!((titles(scope, "introduced").len(), titles(scope, "first_seen_unconfirmed").len(), titles(scope, "escalated").len()), (0, 0, 0));
    assert_eq!(h.count("SELECT count(*) FROM release_issues WHERE release = 'app@1.2.0' AND verdict IS NOT NULL").await, 0);
    assert!(warned(&res, "10 sessions and 10 telemetry events so far, below the minimum (30 sessions or 300 events)"));

    // Thirty-five sessions: now it is said, against the nearest release with enough traffic.
    sessions(&h, &h.a.ingest_key, R3, 25).await;
    h.drain().await;
    let scope = regressions_of(&h, R3).await["data"]["scopes"][0].clone();
    assert_eq!((scope["status"].as_str(), scope["baseline_release"].as_str()), (Some("evaluated"), Some(R2)));
    assert_eq!(titles(&scope, "introduced"), ["AppError: FRESH failed"]);
    // Exposure of "never seen before" is every earlier release, not only the baseline.
    assert_eq!(scope["introduced"][0]["evidence"]["earlier_exposure"], 101);
}

/// Backends have no sessions: the denominator is stored telemetry, and the answer says so.
#[tokio::test]
async fn sessionless_scopes_are_measured_per_stored_event() {
    let h = start().await;
    let node = |release: &str| json!({ "release": release, "environment": "production", "platform": "node" });
    let spans = |n: usize| -> Vec<Value> {
        (0..n).map(|_| json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "request.handled", "occurred_at": now_iso() })).collect()
    };
    let failures = |code: &str, n: usize| -> Vec<Value> { (0..n).map(|_| error(code, None, None)).collect() };

    for chunk in [150, 150, 100] {
        h.ingest(spans(chunk), node("api@1")).await;
    }
    h.ingest(failures("TIMEOUT", 4), node("api@1")).await;
    // Errors alone are not traffic: 300 stored telemetry events are the minimum.
    h.ingest(spans(150), node("api@2")).await;
    h.ingest(failures("TIMEOUT", 16), node("api@2")).await;
    h.drain().await;
    let scope = regressions_of(&h, "api@2").await["data"]["scopes"][0].clone();
    assert_eq!(
        (scope["status"].as_str(), scope["volume"]["events"].as_i64(), scope["volume"]["sessions"].as_i64()),
        (Some("insufficient_data"), Some(150), Some(0))
    );

    h.ingest(spans(150), node("api@2")).await;
    h.drain().await;
    let res = regressions_of(&h, "api@2").await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!((scope["status"].as_str(), scope["basis"].as_str()), (Some("evaluated"), Some("events")));
    // 4 per 400 events → 16 per 300: more than five times the rate, p ≈ 1e-4 — significant, not
    // overwhelming: a candidate that the release's next traffic must confirm (docs/adr/0030).
    assert_eq!(titles(scope, "escalated"), Vec::<String>::new());
    assert_eq!(h.count("SELECT count(*) FROM verdict_candidates WHERE kind = 'error' AND state = 'candidate'").await, 1);
    // The next 300 events of api@2 carry 12 more: the raised rate holds on data the first look never saw.
    h.ingest(spans(150), node("api@2")).await;
    h.ingest(spans(150), node("api@2")).await;
    h.ingest(failures("TIMEOUT", 12), node("api@2")).await;
    h.drain().await;
    let res = regressions_of(&h, "api@2").await;
    let scope = &res["data"]["scopes"][0];
    assert_eq!(titles(scope, "escalated"), ["AppError: TIMEOUT failed"]);
    let e = &scope["escalated"][0]["evidence"];
    assert_eq!((e["target"]["affected"].as_i64(), e["target"]["exposure"].as_i64(), e["baseline"]["exposure"].as_i64()), (Some(28), Some(600), Some(400)));
    assert!((e["rate_ratio"].as_f64().unwrap() - 28.0 / 6.0).abs() < 1e-9);
    assert_eq!(
        (
            e["confirmation"]["decided"].as_str(),
            e["confirmation"]["after_candidate"]["affected"].as_i64(),
            e["confirmation"]["after_candidate"]["exposure"].as_i64()
        ),
        (Some("confirmed"), Some(12), Some(300))
    );
    assert!(warned(&res, "rates are per stored telemetry event"));
    // The errors have no session: the impact says sessions cannot be complete.
    assert_eq!(res["coverage"]["impact"]["sessions"], "lower_bound");
}

#[tokio::test]
async fn regression_alerts_are_delivered_exactly_once() {
    let h = start().await;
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

    // 1.0.0: SLOW in 5 of 100 sessions, BROKEN in 10.
    let s1 = sessions(&h, &h.a.ingest_key, R1, 100).await;
    errors_in(&h, R1, "SLOW", &s1[0..5]).await;
    errors_in(&h, R1, "BROKEN", &s1[5..15]).await;
    let s2 = sessions(&h, &h.a.ingest_key, R2, 50).await;
    h.drain().await;
    let broken = issue_id(&h, "BROKEN").await;
    resolve(&h, &broken, Some(R2)).await;
    assert_eq!(seen.lock().await.len(), 0, "new issues and a resolution are not regressions");

    // 1.1.0: BROKEN comes back (a storm of it), SLOW goes from 5 % to 24 % of sessions.
    // Every batch is drained on its own, so the release is evaluated again and again.
    for round in 0..4 {
        errors_in(&h, R2, "BROKEN", &s2[0..3]).await;
        errors_in(&h, R2, "SLOW", &s2[10 + round * 3..13 + round * 3]).await;
        h.drain().await;
    }
    // SLOW at 12 of 50 against 5 of 100 is significant but not overwhelming: a candidate.
    let scope = regressions_of(&h, R2).await["data"]["scopes"][0].clone();
    assert_eq!(titles(&scope, "escalated"), Vec::<String>::new());
    // 30 more sessions of 1.1.0, SLOW in 8: confirmed on data the candidate look never saw.
    let s3 = sessions(&h, &h.a.ingest_key, R2, 30).await;
    errors_in(&h, R2, "SLOW", &s3[0..8]).await;
    h.drain().await;
    let scope = regressions_of(&h, R2).await["data"]["scopes"][0].clone();
    assert_eq!(titles(&scope, "regressed"), ["AppError: BROKEN failed"]);
    assert_eq!(titles(&scope, "escalated"), ["AppError: SLOW failed"]);
    assert_eq!(scope["escalated"][0]["evidence"]["confirmation"]["decided"], "confirmed");
    assert!(scope["escalated"][0]["alerted_at"].is_string() && scope["regressed"][0]["alerted_at"].is_string());

    // One message per regression: the reopened issue (announced when it happened, never again by
    // the release evaluation) and the escalation (announced once, not once per evaluation).
    let got = seen.lock().await.clone();
    let payloads: Vec<Value> = got.iter().map(|(_, body)| serde_json::from_str(body).unwrap()).collect();
    let mut reasons: Vec<(String, String)> =
        payloads.iter().map(|p| (p["issue"]["title"].as_str().unwrap().to_string(), p["reason"].as_str().unwrap().to_string())).collect();
    reasons.sort();
    assert_eq!(
        reasons,
        [("AppError: BROKEN failed".to_string(), "recurred_after_fix".to_string()), ("AppError: SLOW failed".to_string(), "rate_escalated".to_string())]
    );
    assert!(payloads.iter().all(|p| p["trigger"] == "regression" && p["release"] == R2));
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE state = 'sent'").await, 2);

    // Past the rule's cooldown (which keys the delivery dedup), more of the same still stays quiet:
    // the once-only guard is the verdict row, not the cooldown window.
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE alert_deliveries SET dedup_key = dedup_key || ':expired'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    errors_in(&h, R2, "SLOW", &s2[30..35]).await;
    errors_in(&h, R2, "BROKEN", &s2[30..32]).await;
    h.drain().await;
    assert_eq!(seen.lock().await.len(), 2);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM jobs").await, 0);
}

#[tokio::test]
async fn impact_counts_users_sessions_and_critical_operations_honestly() {
    let h = start().await;
    let s = sessions(&h, &h.a.ingest_key, R1, 3).await;
    let (s_ann, s_bob, s_anon) = (s[0], s[1], s[2]);
    let op = |name: &str, suffix: &str, id: Uuid, session: Uuid, critical: bool, outcome: Option<&str>| {
        let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": format!("{name}.{suffix}"), "occurred_at": now_iso(),
                            "session_id": session, "operation_id": id });
        if critical {
            e["attributes"] = json!({ "critical": true, "cart": "C1" });
        }
        if let Some(o) = outcome {
            e["outcome"] = json!(o);
        }
        e
    };
    let in_op = |mut e: Value, id: Uuid| {
        e["operation_id"] = json!(id);
        e
    };
    let (pay_ann, pay_bob, search, lost) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    h.ingest(
        vec![
            // Ann: checkout fails on the error (twice in the same critical operation).
            op("checkout.pay", "started", pay_ann, s_ann, true, None),
            in_op(error("CARD", Some(s_ann), Some("ann")), pay_ann),
            in_op(error("CARD", Some(s_ann), Some("ann")), pay_ann),
            op("checkout.pay", "failed", pay_ann, s_ann, true, Some("error")),
            // Bob: same error, but the retry inside the operation succeeded.
            op("checkout.pay", "started", pay_bob, s_bob, true, None),
            in_op(error("CARD", Some(s_bob), Some("bob")), pay_bob),
            op("checkout.pay", "completed", pay_bob, s_bob, true, Some("ok")),
            // An anonymous session, in a non-critical operation that never reported a result.
            op("search.run", "started", search, s_anon, false, None),
            in_op(error("CARD", Some(s_anon), None), search),
            // An operation whose own events never arrived, and an error outside any operation.
            in_op(error("CARD", Some(s_anon), None), lost),
            error("CARD", Some(s_anon), None),
        ],
        mobile(R1),
    )
    .await;
    // The backend saw it too: no session, no subject. And one more user on the next release.
    h.ingest(vec![error("CARD", None, None)], mobile(R1)).await;
    let s2 = sessions(&h, &h.a.ingest_key, R2, 1).await;
    h.ingest(vec![error("CARD", Some(s2[0]), Some("cem"))], mobile(R2)).await;
    h.drain().await;
    let issue = issue_id(&h, "CARD").await;

    let res = h.get(&format!("/issues/{issue}/impact")).await;
    let d = &res["data"];
    assert_eq!((d["occurrences"].as_i64(), d["sessions"].as_i64(), d["subjects"].as_i64()), (Some(8), Some(4), Some(3)));
    assert_eq!(d["unattributed"], json!({ "anonymous_sessions": 1, "occurrences_without_subject": 4, "occurrences_without_session": 1 }));
    assert!(d["first_seen_at"].is_string() && d["last_seen_at"].is_string());
    // Per release.
    assert_eq!(d["releases"], 2);
    let by_release: Vec<(&str, i64, i64, i64)> = d["by_release"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["release"].as_str().unwrap(), r["occurrences"].as_i64().unwrap(), r["sessions"].as_i64().unwrap(), r["subjects"].as_i64().unwrap()))
        .collect();
    assert_eq!(by_release, [(R1, 7, 3, 2), (R2, 1, 1, 1)]);
    // Critical operations by name, with how they ended.
    assert_eq!(d["operations"]["distinct"], 4);
    assert_eq!(d["operations"]["occurrences_in_operations"], 5);
    assert_eq!(
        d["operations"]["critical"],
        json!([{ "name": "checkout.pay", "critical": true, "operations": 2, "occurrences": 3, "outcomes": { "ok": 1, "error": 1, "cancelled": 0, "unknown": 0 } }])
    );
    assert_eq!(
        d["operations"]["other"],
        json!([{ "name": "search.run", "critical": false, "operations": 1, "occurrences": 1, "outcomes": { "ok": 0, "error": 0, "cancelled": 0, "unknown": 1 } }])
    );
    assert_eq!(d["operations"]["unnamed"], 1);

    // What is exact and what is only a lower bound, and why.
    let c = &res["coverage"];
    assert_eq!(
        (c["occurrences"].as_str(), c["sessions"].as_str(), c["subjects"].as_str(), c["operations"].as_str()),
        (Some("exact"), Some("lower_bound"), Some("lower_bound"), Some("lower_bound"))
    );
    assert_eq!(c["occurrences_outside_any_operation"], 3);
    assert!(warned(&res, "1 occurrence(s) carry no session id"));
    assert!(warned(&res, "4 occurrence(s) carry no subject id (1 anonymous session(s))"));
    assert!(warned(&res, "1 affected operation(s) have no stored start/result event"));
    assert!(warned(&res, "unverified client claim"));

    // Window and release filters.
    let only_r2 = h.get(&format!("/issues/{issue}/impact?release={R2}")).await;
    assert_eq!((only_r2["data"]["occurrences"].as_i64(), only_r2["data"]["subjects"].as_i64()), (Some(1), Some(1)));
    assert_eq!(only_r2["coverage"]["subjects"], "exact");
    let past = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let before = h.get(&format!("/issues/{issue}/impact?to={past}")).await;
    assert_eq!((before["data"]["occurrences"].as_i64(), before["data"]["sessions"].as_i64()), (Some(0), Some(0)));
    let ancient = h.get(&format!("/issues/{issue}/impact?from=2020-01-01T00:00:00Z")).await;
    assert_eq!(ancient["data"]["occurrences"], 8);
    assert!(warned(&ancient, "clipped to the last 30 days"));

    // The same impact rides along in the issue detail and the investigation bundle.
    let detail = h.get(&format!("/issues/{issue}")).await;
    assert_eq!((detail["data"]["impact"]["subjects"].as_i64(), detail["coverage"]["impact"]["subjects"].as_str()), (Some(3), Some("lower_bound")));
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(bundle["data"]["impact"]["operations"]["critical"][0]["name"], "checkout.pay");
    assert!(bundle["data"]["uncertainties"].to_string().contains("impact: 4 occurrence(s) carry no subject id"));
    let small = h.get(&format!("/issues/{issue}/bundle?max_bytes=4096")).await;
    assert!(serde_json::to_vec(&small["data"]).unwrap().len() <= 4096, "bundle exceeds its byte budget");
    assert_eq!(small["data"]["impact"]["subjects"], 3, "trimming keeps the totals");

    // Once the project's error quota rejects errors, no count may call itself exact.
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/ingest"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "max_errors_per_minute": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let ack = h.ingest((0..6).map(|_| error("CARD", Some(s_ann), Some("ann"))).collect(), mobile(R1)).await;
    let rejected = ack["results"].as_array().unwrap().iter().filter(|r| r["reason"] == "quota_exceeded").count() as i64;
    assert!(rejected >= 4, "{ack}");
    h.drain().await;
    let res = h.get(&format!("/issues/{issue}/impact")).await;
    assert_eq!(res["data"]["occurrences"].as_i64(), Some(8 + 6 - rejected));
    assert_eq!(
        (res["coverage"]["occurrences"].as_str(), res["coverage"]["server_dropped_in_window"]["errors"].as_i64()),
        (Some("lower_bound"), Some(rejected))
    );
    assert!(warned(&res, "were rejected by the project's error quota"));
}

#[tokio::test]
async fn a_fix_is_verified_only_by_enough_traffic_without_recurrence() {
    let h = start().await;
    // 1.0.0: LEAK in 10 of 100 sessions, FLAKY in 5.
    let s1 = sessions(&h, &h.a.ingest_key, R1, 100).await;
    errors_in(&h, R1, "LEAK", &s1[0..10]).await;
    errors_in(&h, R1, "FLAKY", &s1[10..15]).await;
    // The fix release is out and has five sessions when the issues are marked resolved.
    sessions(&h, &h.a.ingest_key, R2, 5).await;
    h.drain().await;
    let (leak, flaky) = (issue_id(&h, "LEAK").await, issue_id(&h, "FLAKY").await);

    // Not resolved: nothing to verify.
    let none = h.get(&format!("/issues/{leak}/fix-verification")).await;
    assert_eq!((none["data"]["state"].clone(), none["data"]["issue_state"].as_str()), (Value::Null, Some("new")));
    assert!(warned(&none, "not resolved"));

    resolve(&h, &leak, Some(R2)).await;
    resolve(&h, &flaky, Some(R2)).await;

    // awaiting_traffic: 10 % of sessions before the fix → 30 clean sessions are required, and the
    // five sessions that predate the resolution do not count.
    let v = h.get(&format!("/issues/{leak}/fix-verification")).await;
    let d = &v["data"];
    assert_eq!((d["state"].as_str(), d["basis"].as_str(), d["fix_release"].as_str()), (Some("awaiting_traffic"), Some("sessions"), Some(R2)));
    assert_eq!(d["pre_fix"], json!({ "affected": 10, "exposure": 100 }));
    assert_eq!((d["required_exposure"].as_i64(), d["exposure_since_fix"].as_i64(), d["remaining_exposure"].as_i64()), (Some(30), Some(0), Some(30)));
    assert!(warned(&v, "`verified` means"));
    // FLAKY was rarer (5 %): it needs twice the traffic.
    assert_eq!(h.get(&format!("/issues/{flaky}/fix-verification")).await["data"]["required_exposure"], 60);

    // Traffic of the OLD release proves nothing about the fix.
    sessions(&h, &h.a.ingest_key, R1, 80).await;
    sessions(&h, &h.a.ingest_key, R2, 29).await;
    h.drain().await;
    let d = h.get(&format!("/issues/{leak}/fix-verification")).await["data"].clone();
    assert_eq!((d["state"].as_str(), d["exposure_since_fix"].as_i64(), d["remaining_exposure"].as_i64()), (Some("awaiting_traffic"), Some(29), Some(1)));

    // verified: the 30th clean session of the fixed release. A later release counts as well.
    sessions(&h, &h.a.ingest_key, R3, 1).await;
    h.drain().await;
    let v = h.get(&format!("/issues/{leak}/fix-verification")).await;
    assert_eq!(
        (v["data"]["state"].as_str(), v["data"]["exposure_since_fix"].as_i64(), v["data"]["remaining_exposure"].as_i64()),
        (Some("verified"), Some(30), Some(0))
    );
    // The issue detail carries the same answer; FLAKY, at 30 of 60, is still waiting.
    assert_eq!(h.get(&format!("/issues/{leak}")).await["data"]["fix_verification"]["state"], "verified");
    assert_eq!(h.get(&format!("/issues/{flaky}/fix-verification")).await["data"]["state"], "awaiting_traffic");
    let list = h.get("/fix-verifications").await;
    let mut states: Vec<(&str, &str)> = list["data"].as_array().unwrap().iter().map(|f| (f["title"].as_str().unwrap(), f["state"].as_str().unwrap())).collect();
    states.sort();
    assert_eq!(states, [("AppError: FLAKY failed", "awaiting_traffic"), ("AppError: LEAK failed", "verified")]);
    assert_eq!(h.get("/fix-verifications?state=verified").await["data"].as_array().unwrap().len(), 1);
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/fix-verifications?state=fixed").await.0, 400);

    // A late upload from the old build is not a recurrence (it predates the fix by release).
    errors_in(&h, R1, "FLAKY", &s1[40..41]).await;
    h.drain().await;
    assert_eq!(h.get(&format!("/issues/{flaky}/fix-verification")).await["data"]["state"], "awaiting_traffic");

    // recurred: FLAKY shows up in the release after the fix. Linked to that release's regressions.
    let s3 = sessions(&h, &h.a.ingest_key, R3, 2).await;
    let again = error("FLAKY", Some(s3[0]), None);
    let again_id = again["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![again], mobile(R3)).await;
    h.drain().await;
    let v = h.get(&format!("/issues/{flaky}/fix-verification")).await;
    assert_eq!((v["data"]["state"].as_str(), v["data"]["issue_state"].as_str()), (Some("recurred"), Some("regressed")));
    assert_eq!(v["data"]["recurrence"]["release"], R3);
    assert_eq!(v["data"]["recurrence"]["event_id"], again_id.as_str());
    assert!(v["evidence_refs"].as_array().unwrap().contains(&json!(format!("event:{again_id}"))));
    let scope = regressions_of(&h, R3).await["data"]["scopes"][0].clone();
    assert_eq!(titles(&scope, "regressed"), ["AppError: FLAKY failed"]);
    assert_eq!(scope["regressed"][0]["regression"]["event_id"], again_id.as_str());

    // Even a verified fix is only as good as the next occurrence.
    h.ingest(vec![error("LEAK", Some(s3[1]), None)], mobile(R3)).await;
    h.drain().await;
    assert_eq!(h.get(&format!("/issues/{leak}/fix-verification")).await["data"]["state"], "recurred");
    assert_eq!(h.get("/fix-verifications?state=recurred").await["data"].as_array().unwrap().len(), 2);

    // Resolved again, this time in a release nobody has seen yet: waiting, and it says for what.
    resolve(&h, &leak, Some("app@2.0.0")).await;
    let v = h.get(&format!("/issues/{leak}/fix-verification")).await;
    assert_eq!((v["data"]["state"].as_str(), v["data"]["exposure_since_fix"].as_i64()), (Some("awaiting_traffic"), Some(0)));
    assert!(v["data"]["reason"].as_str().unwrap().contains("has not reported any event yet"));
    // Old releases keep reporting sessions; none of them carries the fix.
    sessions(&h, &h.a.ingest_key, R3, 40).await;
    h.drain().await;
    assert_eq!(h.get(&format!("/issues/{leak}/fix-verification")).await["data"]["exposure_since_fix"], 0);

    // A resolution without a recorded baseline is never called verified.
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("UPDATE issues SET fix_baseline = NULL WHERE state = 'resolved'").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(h.get(&format!("/issues/{leak}/fix-verification")).await["data"]["state"], "not_tracked");
}

#[tokio::test]
async fn subject_deletion_takes_the_user_out_of_the_rollups() {
    let h = start().await;
    let s = sessions(&h, &h.a.ingest_key, R1, 3).await;
    h.ingest(
        vec![
            error("CARD", Some(s[0]), Some("ann")),
            error("CARD", Some(s[0]), Some("ann")),
            error("CARD", Some(s[1]), Some("bob")),
            error("CARD", Some(s[2]), None),
        ],
        mobile(R1),
    )
    .await;
    h.drain().await;
    assert_eq!(h.count("SELECT occurrences * 10 + sessions FROM release_issues").await, 43);

    let res =
        h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.admin_key).json(&json!({ "subject_id": "ann" })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;
    // Ann's two occurrences, her affected session and her session itself are gone everywhere.
    assert_eq!(h.count("SELECT occurrences * 10 + sessions FROM release_issues").await, 22);
    assert_eq!(h.count("SELECT sessions FROM release_scopes").await, 2);
    assert_eq!(h.count(ROLLUP_DRIFT).await, 0);
    let issue = issue_id(&h, "CARD").await;
    let impact = h.get(&format!("/issues/{issue}/impact")).await;
    assert_eq!((impact["data"]["occurrences"].as_i64(), impact["data"]["sessions"].as_i64(), impact["data"]["subjects"].as_i64()), (Some(2), Some(2), Some(1)));
    assert!(!impact.to_string().contains("ann"));
}

/// Counts in tenant B through its own RLS-bound transaction.
async fn count_as(h: &Harness, t: &Tenant, sql: &'static str) -> i64 {
    let mut tx = h.db.tenant_tx(t.tenant_id).await.unwrap();
    sqlx::query(sql).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

#[tokio::test]
async fn verdicts_impact_and_fixes_are_tenant_scoped() {
    let h = start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await; // same slug, same release names

    // Tenant A: a release that introduces an issue and regresses a resolved one.
    let s1 = sessions(&h, &h.a.ingest_key, R1, 60).await;
    errors_in(&h, R1, "FIXED", &s1[0..6]).await;
    let s2 = sessions(&h, &h.a.ingest_key, R2, 40).await;
    h.drain().await;
    let fixed = issue_id(&h, "FIXED").await;
    resolve(&h, &fixed, Some(R2)).await;
    errors_in(&h, R2, "FIXED", &s2[0..1]).await;
    h.ingest(s2[1..6].iter().map(|s| error("NEW", Some(*s), Some("a-user"))).collect(), mobile(R2)).await;
    // Tenant B: the same release names, clean except for one error of its own.
    sessions(&h, &b.ingest_key, R1, 60).await;
    let b2 = sessions(&h, &b.ingest_key, R2, 40).await;
    let (status, _) = h.ingest_as(&b.ingest_key, vec![error("B_ONLY", Some(b2[0]), Some("b-user"))], mobile(R2)).await;
    assert_eq!(status, 200);
    h.drain().await;

    let a = regressions_of(&h, R2).await;
    assert_eq!(a["data"]["scopes"][0]["summary"]["counts"]["introduced"], 1);
    assert_eq!(a["data"]["impact"]["subjects"], 1);

    // B reads its own release of the same name: none of A's issues, volumes or users.
    let (status, theirs) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/releases/{R2}/regressions")).await;
    assert_eq!(status, 200);
    let scope = &theirs["data"]["scopes"][0];
    assert_eq!((scope["volume"]["sessions"].as_i64(), scope["baseline_volume"]["sessions"].as_i64()), (Some(40), Some(60)));
    assert_eq!((titles(scope, "introduced").len(), titles(scope, "regressed").len()), (0, 0));
    assert_eq!(titles(scope, "first_seen_unconfirmed"), ["AppError: B_ONLY failed"]);
    let text = theirs.to_string();
    assert!(!text.contains("NEW failed") && !text.contains("FIXED failed") && !text.contains(&fixed));
    let (_, list) = h.get_as(&b.read_key, "/api/v1/projects/app/fix-verifications").await;
    assert_eq!(list["data"], json!([]));

    // A's issue and A's project id answer B exactly like something that does not exist.
    let random = Uuid::now_v7();
    for path in [
        format!("/api/v1/projects/app/issues/{fixed}/impact"),
        format!("/api/v1/projects/app/issues/{fixed}/fix-verification"),
        format!("/api/v1/projects/{}/releases/{R2}/regressions", h.a.project_id),
        format!("/api/v1/projects/{}/fix-verifications", h.a.project_id),
    ] {
        let (status, body) = h.get_as(&b.read_key, &path).await;
        assert_eq!(status, 404, "{path} leaked: {body}");
    }
    let (s1, b1) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/issues/{fixed}/impact")).await;
    let (s2, b2) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/issues/{random}/impact")).await;
    assert_eq!((s1, &b1), (s2, &b2), "existing-but-foreign and non-existent must be indistinguishable");
    // Key kinds: the public ingest key reads nothing.
    let (status, _) = h.get_as(&h.a.ingest_key, &format!("/api/v1/projects/app/releases/{R2}/regressions")).await;
    assert!(status == 401 || status == 403, "ingest key read answered {status}");

    // Database level: the rollups are bound by row level security like every tenant table.
    assert_eq!(count_as(&h, &b, "SELECT count(*) FROM release_scopes").await, 2);
    assert_eq!(count_as(&h, &b, "SELECT count(*) FROM release_issues").await, 1);
    let foreign: i64 = {
        let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
        sqlx::query("SELECT (SELECT count(*) FROM release_scopes WHERE tenant_id = $1) + (SELECT count(*) FROM release_issues WHERE tenant_id = $1)")
            .bind(h.a.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(foreign, 0, "tenant B can see tenant A's release rollups");
    let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
    let insert = sqlx::query("INSERT INTO release_scopes (tenant_id, project_id, release, first_seen_at, last_seen_at) VALUES ($1, $2, 'x', now(), now())")
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .execute(&mut *tx)
        .await;
    assert!(insert.is_err(), "cross-tenant insert must fail");
}

fn views(n: usize) -> Vec<Value> {
    (0..n).map(|_| json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "listing.view", "occurred_at": now_iso() })).collect()
}

const R1_EVENTS: &str = "SELECT COALESCE(sum(events), 0)::bigint FROM release_scopes WHERE release = 'app@1.0.0'";
const R2_EVENTS: &str = "SELECT COALESCE(sum(events), 0)::bigint FROM release_scopes WHERE release = 'app@1.1.0'";

/// Production does not write a release's traffic row from every ingest transaction (concurrent
/// batches of one release would queue behind its row lock); every other test here runs with
/// that deferral off. This one runs with it on: nothing is lost, nothing is counted twice.
#[tokio::test]
async fn release_traffic_deferred_by_ingest_is_exact_once_written() {
    // An interval no test run reaches: after a scope's first batch only a flush writes.
    let h = Harness::start_deferring_release_traffic(3600.0).await;

    // The first batch of a release writes in its own transaction: the scope exists, ordered and
    // counted, as soon as that batch is acknowledged.
    let mut first = views(10);
    first.push(error("BOOM", None, None));
    h.ingest(first.clone(), mobile(R1)).await;
    assert_eq!(h.count(R1_EVENTS).await, 10, "errors are not traffic");
    assert_eq!(h.count("SELECT count(*) FROM release_scopes WHERE first_seen_at = last_seen_at").await, 1);

    // More batches, some at once, one of them a redelivery: none of them touches the row.
    let (a, b, c, d) =
        tokio::join!(h.ingest(views(20), mobile(R1)), h.ingest(views(20), mobile(R1)), h.ingest(views(20), mobile(R1)), h.ingest(first.clone(), mobile(R1)));
    assert!([&a, &b, &c].iter().all(|r| r["results"].as_array().unwrap().iter().all(|e| e["status"] == "accepted")));
    assert!(d["results"].as_array().unwrap().iter().all(|e| e["status"] == "duplicate"), "{d}");
    h.ingest(views(7), mobile(R1)).await;
    assert_eq!(h.count(R1_EVENTS).await, 10, "still what the first batch wrote");
    // Another release is another scope: its first batch writes immediately.
    h.ingest(views(5), mobile(R2)).await;
    assert_eq!(h.count(R2_EVENTS).await, 5);
    // The worker does not depend on the deferred part: the release is known and evaluated.
    h.drain().await;
    let res = regressions_of(&h, R1).await;
    assert_eq!(res["data"]["scopes"].as_array().unwrap().len(), 1, "{res}");
    assert_ne!(res["data"]["scopes"][0]["status"], "pending", "{res}");

    // One write brings the row up to date: every stored event once, the duplicate not again.
    assert_eq!(h.server.traffic.flush(&h.db).await.unwrap(), 1);
    assert_eq!(h.count(R1_EVENTS).await, 77);
    assert_eq!(h.count(R1_EVENTS).await, h.count("SELECT count(*) FROM events WHERE release = 'app@1.0.0' AND kind = 'domain'").await);
    assert_eq!(h.count("SELECT count(*) FROM release_scopes WHERE release = 'app@1.0.0' AND last_seen_at > first_seen_at").await, 1);
    assert_eq!(h.count(R2_EVENTS).await, 5);
    // Nothing is pending any more.
    assert_eq!(h.server.traffic.flush(&h.db).await.unwrap(), 0);
    assert_eq!(h.count(R1_EVENTS).await, 77);
}

#[tokio::test]
async fn a_batch_after_the_interval_carries_the_deferred_release_traffic_with_it() {
    let h = Harness::start_deferring_release_traffic(0.05).await;
    h.ingest(views(10), mobile(R1)).await;
    h.ingest(views(10), mobile(R1)).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    // No flush: under traffic the next due batch writes for the ones before it.
    h.ingest(views(10), mobile(R1)).await;
    assert_eq!(h.count(R1_EVENTS).await, 30);
    assert_eq!(h.server.traffic.flush(&h.db).await.unwrap(), 0);
}
