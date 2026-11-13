//! Feature flag / experiment correlation (P3 F10, docs/adr/0015), through real ingest and the
//! worker: sessions declare their flags, errors carry the set in effect, and the read side says
//! which variant an issue is over-represented in — or that it cannot say.

use argus_e2e::{Harness, Tenant, now_iso};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const R: &str = "shop@3.2.0";

/// Bulk traffic would trip the default per-project rate limit, which is not under test here.
async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn web(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "web" })
}

async fn send(h: &Harness, key: &str, release: &str, events: Vec<Value>) {
    for chunk in events.chunks(150) {
        let (status, body) = h.ingest_as(key, chunk.to_vec(), web(release)).await;
        assert_eq!(status, 200, "{body}");
        let rejected: Vec<&Value> = body["results"].as_array().unwrap().iter().filter(|r| r["status"] != "accepted").collect();
        assert!(rejected.is_empty(), "{rejected:?}");
    }
}

/// `session.start` of one session, with the flags it declares (none when `flags` is null).
fn session_start(session: Uuid, flags: &Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": session });
    if !flags.is_null() {
        e["flags"] = flags.clone();
    }
    e
}

/// One error of the issue identified by `code`, with the flags in effect.
fn error(code: &str, session: Option<Uuid>, flags: &Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code,
                        "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } });
    if let Some(s) = session {
        e["session_id"] = json!(s);
    }
    if !flags.is_null() {
        e["flags"] = flags.clone();
    }
    e
}

async fn issue_id(h: &Harness, code: &str) -> String {
    let list = h.get(&format!("/issues?q={code}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {code}: {list}")).to_string()
}

async fn flags_of(h: &Harness, issue: &str) -> Value {
    h.get(&format!("/issues/{issue}/flags")).await
}

fn warned(envelope: &Value, needle: &str) -> bool {
    envelope["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(needle))
}

fn flag<'a>(envelope: &'a Value, name: &str) -> &'a Value {
    envelope["data"]["flags"].as_array().unwrap().iter().find(|f| f["flag"] == name).unwrap_or_else(|| panic!("flag {name} not listed: {envelope}"))
}

fn variant<'a>(flag: &'a Value, name: &str) -> &'a Value {
    flag["variants"].as_array().unwrap().iter().find(|v| v["variant"] == name).unwrap_or_else(|| panic!("variant {name} not listed: {flag}"))
}

/// `flag=variant:sessions/declared` of every exposure pair of tenant A.
async fn exposure(h: &Harness) -> Vec<String> {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let rows =
        sqlx::query("SELECT flag_key, variant, sum(sessions)::bigint AS s, sum(sessions_declared)::bigint AS d FROM flag_exposure GROUP BY 1, 2 ORDER BY 1, 2")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    rows.iter().map(|r| format!("{}={}:{}/{}", r.get::<String, _>(0), r.get::<String, _>(1), r.get::<i64, _>(2), r.get::<i64, _>(3))).collect()
}

/// Scalar query as the runtime role inside `tenant` (RLS applies).
async fn count_as(h: &Harness, tenant: Uuid, sql: &'static str) -> i64 {
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    sqlx::query(sql).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

fn checkout_flags(i: usize) -> Value {
    json!({ "checkout_v2": if i < 40 { "on" } else { "off" } })
}

/// 100 sessions that declare `checkout_v2` (40 on, 60 off) and 12 PAY errors in sessions `hit`.
async fn checkout_traffic(h: &Harness, key: &str, hit: std::ops::Range<usize>) {
    let sessions: Vec<Uuid> = (0..100).map(|_| Uuid::now_v7()).collect();
    send(h, key, R, sessions.iter().enumerate().map(|(i, s)| session_start(*s, &checkout_flags(i))).collect()).await;
    send(h, key, R, hit.map(|i| error("PAY", Some(sessions[i]), &checkout_flags(i))).collect()).await;
}

/// xorshift64*: the same stream on every machine.
struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[tokio::test]
async fn an_error_that_happens_only_under_one_variant_is_reported_as_such_with_numbers() {
    let h = start().await;
    // 100 sessions of one release. 40 have the new checkout, 60 the old one; the theme is
    // independent of both. Every session declares its flags when it starts.
    let sessions: Vec<Uuid> = (0..100).map(|_| Uuid::now_v7()).collect();
    let flags_of_session = |i: usize| json!({ "checkout_v2": if i < 40 { "on" } else { "off" }, "theme": if i.is_multiple_of(2) { "dark" } else { "light" }, "new_token_flow": i.is_multiple_of(5) });
    send(&h, &h.a.ingest_key, R, sessions.iter().enumerate().map(|(i, s)| session_start(*s, &flags_of_session(i))).collect()).await;
    // PAY fails in 12 sessions, all with the new checkout. SLOW fails in 14 of them and in 2 of the others.
    let pay: Vec<Value> = (0..12).map(|i| error("PAY", Some(sessions[i]), &flags_of_session(i))).collect();
    let pay_event = pay[0]["event_id"].as_str().unwrap().to_string();
    send(&h, &h.a.ingest_key, R, pay).await;
    let slow: Vec<usize> = (20..34).chain([50, 51]).collect();
    send(&h, &h.a.ingest_key, R, slow.iter().map(|i| error("SLOW", Some(sessions[*i]), &flags_of_session(*i))).collect()).await;
    // A second error in an already affected session is an occurrence, not another session.
    send(&h, &h.a.ingest_key, R, vec![error("PAY", Some(sessions[0]), &flags_of_session(0))]).await;
    h.drain().await;

    // ---- only ----------------------------------------------------------------------------
    let pay_issue = issue_id(&h, "PAY").await;
    let answer = flags_of(&h, &pay_issue).await;
    let data = &answer["data"];
    assert_eq!(data["status"], "associated", "{answer}");
    assert_eq!(
        data["affected"],
        json!({ "occurrences": 13, "occurrences_with_flags": 13, "occurrences_without_session": 0, "sessions": 12, "sessions_with_flags": 12, "sessions_with_declared_flags": 12 })
    );
    let findings = data["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{findings:?}");
    let f = &findings[0];
    assert_eq!((f["flag"].as_str(), f["variant"].as_str(), f["verdict"].as_str()), (Some("checkout_v2"), Some("on"), Some("only")));
    assert_eq!(
        (f["affected_sessions"].as_i64(), f["exposed_sessions"].as_i64(), f["other_affected_sessions"].as_i64(), f["other_exposed_sessions"].as_i64()),
        (Some(12), Some(40), Some(0), Some(60))
    );
    assert_eq!(f["affected_occurrences"], 13);
    assert!(f["p_value"].as_f64().unwrap() < f["p_threshold"].as_f64().unwrap());
    let summary = data["summary"].as_str().unwrap();
    assert!(summary.starts_with("Occurs only with `checkout_v2=on`: all 12 affected sessions"), "{summary}");
    assert!(summary.contains("40 sessions had it") && summary.contains("none of the 60 sessions with another variant"), "{summary}");
    // Never a cause.
    assert!(!summary.to_lowercase().contains("caus"));
    assert!(data["cannot_conclude"][0].as_str().unwrap().starts_with("That a flag causes the issue"));
    assert!(warned(&answer, "where the issue occurs, not why"));
    // The other flags were compared and are not findings; a flag whose NAME contains a
    // sensitive word is a flag like any other.
    assert_eq!(data["comparisons"], 4);
    assert_eq!(flag(&answer, "theme")["status"], "tested");
    assert_eq!(variant(flag(&answer, "theme"), "dark")["verdict"], "not_associated");
    // Only 20 sessions had it switched on: below the floor, so it is listed and not compared.
    let token_flow = flag(&answer, "new_token_flow");
    assert_eq!((token_flow["status"].as_str(), variant(token_flow, "true")["exposed_sessions"].as_i64()), (Some("insufficient_data"), Some(20)));
    assert_eq!(variant(token_flow, "true")["reason"], "fewer than the minimum sessions had this variant");
    assert_eq!(answer["coverage"]["exposure"], "declared");
    assert_eq!(data["scopes"], json!([{ "environment": "production", "release": R }]));
    assert_eq!(data["thresholds"]["min_exposed_sessions_per_side"], 30);

    // ---- mostly --------------------------------------------------------------------------
    let slow_issue = issue_id(&h, "SLOW").await;
    let answer = flags_of(&h, &slow_issue).await;
    let f = &answer["data"]["findings"][0];
    assert_eq!((f["flag"].as_str(), f["variant"].as_str(), f["verdict"].as_str()), (Some("checkout_v2"), Some("on"), Some("mostly")), "{answer}");
    assert_eq!((f["affected_sessions"].as_i64(), f["other_affected_sessions"].as_i64()), (Some(14), Some(2)));
    assert!((f["rate_ratio"].as_f64().unwrap() - 10.5).abs() < 1e-9);
    let summary = answer["data"]["summary"].as_str().unwrap();
    assert!(summary.starts_with("Occurs mostly with `checkout_v2=on`: 14 of 16 affected sessions had it"), "{summary}");
    assert!(summary.contains("35 % of the 40 sessions") && summary.contains("3.3 % of the 60") && summary.contains("(10.5×)"), "{summary}");
    assert_eq!(answer["data"]["findings"].as_array().unwrap().len(), 1);

    // ---- the same answer on the other surfaces -------------------------------------------
    let event = h.get(&format!("/events/{pay_event}")).await;
    assert_eq!(event["data"]["flags"], json!({ "checkout_v2": "on", "theme": "dark", "new_token_flow": true }));
    let bundle = h.get(&format!("/issues/{pay_issue}/bundle")).await;
    assert_eq!(bundle["data"]["flags"]["status"], "associated");
    assert_eq!(bundle["data"]["flags"]["findings"][0]["verdict"], "only");
    assert!(bundle["data"]["samples"][0]["flags"].is_object(), "samples carry the flags for the reproduction recipe");
    let handoff = h.get(&format!("/issues/{pay_issue}/handoff")).await;
    assert_eq!(handoff["data"]["evidence"]["flags"]["findings"][0]["flag"], "checkout_v2");
    // One release filter: the same numbers; another release: nothing.
    let filtered = h.get(&format!("/issues/{pay_issue}/flags?release={R}")).await;
    assert_eq!(filtered["data"]["findings"][0]["exposed_sessions"], 40);
    assert_eq!(h.get(&format!("/issues/{pay_issue}/flags?release=shop@0.0.1")).await["data"]["status"], "no_occurrences");

    // ---- exactly once: nothing is counted twice when the worker sees an event again --------
    let before = h.count("SELECT COALESCE(sum(sessions), 0)::bigint FROM flag_exposure").await;
    assert_eq!(before, 300, "100 sessions × 3 flags");
    assert_eq!(h.count("SELECT COALESCE(sum(sessions_declared), 0)::bigint FROM flag_exposure").await, 300);
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let rows = sqlx::query("SELECT event_id, received_at FROM events WHERE kind IN ('session', 'error')").fetch_all(&mut *tx).await.unwrap();
    for r in &rows {
        argus_storage_postgres::flags::observe_event(&mut tx, h.a.tenant_id, h.a.project_id, r.get("event_id"), r.get("received_at")).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(rows.len(), 100 + 13 + 16);
    assert_eq!(h.count("SELECT COALESCE(sum(sessions), 0)::bigint FROM flag_exposure").await, before);
    assert_eq!(h.count("SELECT count(*) FROM occurrence_flags").await, 29);
    assert_eq!(flags_of(&h, &pay_issue).await["data"]["findings"][0]["exposed_sessions"], 40);
}

#[tokio::test]
async fn many_flags_with_no_association_stay_unflagged() {
    let h = start().await;
    // 300 sessions, 25 flags with 2 or 3 variants in uneven splits, assigned independently of
    // everything. An error hits 36 sessions, independently of every flag. Fixed seed.
    let mut rng = Rng(777);
    let sessions: Vec<Uuid> = (0..300).map(|_| Uuid::now_v7()).collect();
    let mut flag_sets: Vec<Value> = Vec::new();
    for _ in 0..sessions.len() {
        let mut set = Map::new();
        for f in 0..25 {
            let variants = 2 + (f % 2);
            let v = ((rng.unit() * rng.unit().mul_add(0.6, 0.7)) * variants as f64) as usize;
            set.insert(format!("exp_{f:02}"), json!(format!("v{}", v.min(variants - 1))));
        }
        flag_sets.push(Value::Object(set));
    }
    send(&h, &h.a.ingest_key, R, sessions.iter().zip(&flag_sets).map(|(s, f)| session_start(*s, f)).collect()).await;
    let hit: Vec<usize> = (0..sessions.len()).filter(|_| rng.unit() < 0.12).collect();

    assert_eq!(hit.len(), 29, "the seed fixes the affected sessions");
    send(&h, &h.a.ingest_key, R, hit.iter().map(|i| error("NOISE", Some(sessions[*i]), &flag_sets[*i])).collect()).await;
    h.drain().await;

    let answer = flags_of(&h, &issue_id(&h, "NOISE").await).await;
    let data = &answer["data"];
    assert_eq!(data["status"], "no_association", "{}", data["summary"]);
    assert_eq!(data["findings"], json!([]));
    // It did compare — this is a verdict, not an abstention.
    let comparisons = data["comparisons"].as_i64().unwrap();
    assert!(comparisons >= 50, "{comparisons} comparisons");
    assert_eq!(answer["coverage"]["flags_compared"], 25);
    assert!(data["summary"].as_str().unwrap().contains(&format!("{comparisons} comparison(s) over 25 flag(s)")));
    // The data do contain a chance pattern, as 25 unrelated flags will: 16 of the 29 affected
    // sessions had exp_13=v2, a variant only 88 of 300 sessions had (p ≈ 0.003, about 3× the rate of the
    // rest). Compared on its own — a flag with three variants, level 0.01 / 3 — it would have
    // been reported as "mostly". As one of this answer's comparisons it is not.
    let chance = variant(flag(&answer, "exp_13"), "v2");
    assert_eq!((chance["affected_sessions"].as_i64(), chance["exposed_sessions"].as_i64()), (Some(16), Some(88)), "{chance}");
    let p = chance["p_value"].as_f64().unwrap();
    assert!(p < 0.01 / 3.0 && chance["rate_ratio"].as_f64().unwrap() >= 2.0, "{chance}");
    assert!(p > chance["p_threshold"].as_f64().unwrap() && chance["verdict"] == "not_associated", "{chance}");
    assert!(
        data["flags"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["variants"].as_array().unwrap())
            .all(|v| v["verdict"] == "not_associated" || v["verdict"] == "not_tested")
    );
    assert_eq!(h.get(&format!("/issues/{}/bundle", data["issue_id"].as_str().unwrap())).await["data"]["flags"]["findings"], json!([]));
}

#[tokio::test]
async fn unknown_exposure_and_too_little_data_are_answers() {
    let h = start().await;
    let on = json!({ "checkout_v2": "on" });
    // ---- flags only on errors: no denominator ---------------------------------------------
    // 60 sessions start without declaring flags (an SDK from before the feature, or flags passed
    // per capture). 8 of them fail, and those 8 errors all say checkout_v2=on.
    let sessions: Vec<Uuid> = (0..60).map(|_| Uuid::now_v7()).collect();
    send(&h, &h.a.ingest_key, R, sessions.iter().map(|s| session_start(*s, &Value::Null)).collect()).await;
    send(&h, &h.a.ingest_key, R, sessions[0..8].iter().map(|s| error("UNDECLARED", Some(*s), &on)).collect()).await;
    // A backend error: flags per capture, no session at all.
    send(&h, &h.a.ingest_key, R, (0..6).map(|_| error("BACKEND", None, &on)).collect()).await;
    // ---- declared, but too few affected sessions ------------------------------------------
    let declared: Vec<Uuid> = (0..80).map(|_| Uuid::now_v7()).collect();
    send(&h, &h.a.ingest_key, R, declared.iter().enumerate().map(|(i, s)| session_start(*s, &json!({ "banner": if i < 40 { "a" } else { "b" } }))).collect())
        .await;
    send(&h, &h.a.ingest_key, R, declared[0..3].iter().map(|s| error("RARE", Some(*s), &json!({ "banner": "a" }))).collect()).await;
    // ---- no flags at all ------------------------------------------------------------------
    send(&h, &h.a.ingest_key, R, vec![error("PLAIN", Some(sessions[20]), &Value::Null)]).await;
    h.drain().await;

    let answer = flags_of(&h, &issue_id(&h, "UNDECLARED").await).await;
    assert_eq!(answer["data"]["status"], "exposure_unknown", "{answer}");
    assert_eq!(answer["data"]["findings"], json!([]));
    let summary = answer["data"]["summary"].as_str().unwrap();
    assert!(summary.starts_with("8 affected session(s) reported flags, but only with the error"), "{summary}");
    let f = flag(&answer, "checkout_v2");
    assert_eq!((f["status"].as_str(), f["affected_sessions"].as_i64(), f["affected_sessions_reported"].as_i64()), (Some("exposure_unknown"), Some(0), Some(8)));
    // What IS known is still shown: all 8 affected sessions said `on` — and the 8 "sessions
    // reporting" are those same sessions, which is exactly why it is not a denominator.
    assert_eq!((variant(f, "on")["affected_occurrences"].as_i64(), variant(f, "on")["sessions_reporting"].as_i64()), (Some(8), Some(8)));
    assert_eq!(variant(f, "on")["verdict"], "not_tested");
    assert_eq!(answer["coverage"]["exposure"], "unknown");
    // …and how to get a denominator.
    assert!(warned(&answer, "call setFlags()") && warned(&answer, "session.start"), "{}", answer["warnings"]);

    let answer = flags_of(&h, &issue_id(&h, "BACKEND").await).await;
    assert_eq!(answer["data"]["status"], "exposure_unknown");
    assert!(answer["data"]["summary"].as_str().unwrap().starts_with("6 occurrence(s) reported flags, but outside any session"));
    assert!(warned(&answer, "6 occurrence(s) carry no session id"));

    let answer = flags_of(&h, &issue_id(&h, "RARE").await).await;
    assert_eq!(answer["data"]["status"], "insufficient_data", "{answer}");
    let f = flag(&answer, "banner");
    assert_eq!(f["status"], "insufficient_data");
    assert!(f["reason"].as_str().unwrap().contains("3 affected session(s) report this flag; at least 5 are needed"));
    assert_eq!(answer["data"]["comparisons"], 0);
    // All three affected sessions had `a` — and that is still not a finding.
    assert_eq!(
        (variant(f, "a")["affected_sessions"].as_i64(), variant(f, "a")["exposed_sessions"].as_i64(), variant(f, "b")["exposed_sessions"].as_i64()),
        (Some(3), Some(40), Some(40))
    );
    assert_eq!(answer["data"]["findings"], json!([]));

    let answer = flags_of(&h, &issue_id(&h, "PLAIN").await).await;
    assert_eq!((answer["data"]["status"].as_str(), answer["data"]["flags"].clone()), (Some("no_flags"), json!([])));
}

#[tokio::test]
async fn exposure_follows_what_a_session_declares_over_time() {
    let h = start().await;
    let s = Uuid::now_v7();
    // The session starts before its flags are known; the first sign of them is an error.
    send(&h, &h.a.ingest_key, R, vec![session_start(s, &Value::Null)]).await;
    send(&h, &h.a.ingest_key, R, vec![error("EARLY", Some(s), &json!({ "plan": "a", "beta": true }))]).await;
    h.drain().await;
    assert_eq!(exposure(&h).await, ["beta=true:1/0", "plan=a:1/0"], "seen, not declared");
    // Then the SDK declares the settled set (`session.flags`): the same pairs become declared,
    // the session is not counted again.
    let declare = |flags: Value| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.flags", "occurred_at": now_iso(), "session_id": s, "flags": flags });
    send(&h, &h.a.ingest_key, R, vec![declare(json!({ "plan": "a", "beta": true }))]).await;
    h.drain().await;
    assert_eq!(exposure(&h).await, ["beta=true:1/1", "plan=a:1/1"]);
    // The variant changes mid-session: the session was exposed to both.
    send(&h, &h.a.ingest_key, R, vec![declare(json!({ "plan": "b", "beta": true }))]).await;
    h.drain().await;
    assert_eq!(exposure(&h).await, ["beta=true:1/1", "plan=a:1/1", "plan=b:1/1"]);
    // A flag that streams values is cut off per session instead of filling the rollup.
    send(&h, &h.a.ingest_key, R, (0..30).map(|i| declare(json!({ "price": i }))).collect()).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM flag_exposure WHERE flag_key = 'price'").await, 8);
    // String variants were scrubbed at ingest: nothing personal reaches the rollup.
    send(&h, &h.a.ingest_key, R, vec![declare(json!({ "owner": "ali@example.com" }))]).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM flag_exposure WHERE variant LIKE '%@%'").await, 0);
    assert_eq!(h.count("SELECT count(*) FROM flag_exposure WHERE flag_key = 'owner' AND variant = '[email]'").await, 1);

    // Retention: gone with the session aggregate, not before.
    let retention = argus_storage_postgres::maintenance::Retention::default();
    let now = chrono::Utc::now();
    h.db.retention_tenant(h.a.tenant_id, retention, now).await.unwrap();
    assert!(h.count("SELECT count(*) FROM flag_exposure").await > 0);
    assert_eq!(h.count("SELECT count(*) FROM occurrence_flags").await, 1);
    h.db.retention_tenant(h.a.tenant_id, retention, now + chrono::Duration::days(retention.aggregate_days + 1)).await.unwrap();
    assert_eq!((h.count("SELECT count(*) FROM flag_exposure").await, h.count("SELECT count(*) FROM session_flags").await), (0, 0));
    assert_eq!(h.count("SELECT count(*) FROM occurrence_flags").await, 0, "gone with the occurrence");
}

#[tokio::test]
async fn flags_of_one_tenant_are_invisible_to_and_unaffected_by_another() {
    let h = start().await;
    let b: Tenant = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    // Tenant A: the issue is tied to `on`. Tenant B: the same code, tied to `off`.
    checkout_traffic(&h, &h.a.ingest_key, 0..12).await;
    checkout_traffic(&h, &b.ingest_key, 40..52).await;
    // Tenant B also has far more traffic on the same flag in the same release name. Counted
    // into tenant A's denominator it would change A's answer.
    let extra: Vec<Uuid> = (0..400).map(|_| Uuid::now_v7()).collect();
    send(&h, &b.ingest_key, R, extra.iter().map(|s| session_start(*s, &json!({ "checkout_v2": "on" }))).collect()).await;
    h.drain().await;

    let issue_a = issue_id(&h, "PAY").await;
    let a = flags_of(&h, &issue_a).await;
    let f = &a["data"]["findings"][0];
    assert_eq!(
        (f["variant"].as_str(), f["verdict"].as_str(), f["exposed_sessions"].as_i64(), f["other_exposed_sessions"].as_i64()),
        (Some("on"), Some("only"), Some(40), Some(60)),
        "{a}"
    );

    let (status, list_b) = h.get_as(&b.read_key, "/api/v1/projects/app/issues?q=PAY").await;
    assert_eq!(status, 200);
    let issue_b = list_b["data"][0]["id"].as_str().unwrap();
    assert_ne!(issue_b, issue_a);
    let (_, theirs) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/issues/{issue_b}/flags")).await;
    let f = &theirs["data"]["findings"][0];
    assert_eq!(
        (f["variant"].as_str(), f["verdict"].as_str(), f["exposed_sessions"].as_i64(), f["other_exposed_sessions"].as_i64()),
        (Some("off"), Some("only"), Some(60), Some(440)),
        "{theirs}"
    );

    // The other tenant's issue does not exist here; an ingest key reads nothing.
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/app/issues/{issue_a}/flags")).await.0, 404);
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue_b}/flags")).await.0, 404);
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/{}/issues/{issue_a}/flags", h.a.project_id)).await.0, 404);
    assert_eq!(h.get_as(&h.a.ingest_key, &format!("/api/v1/projects/app/issues/{issue_a}/flags")).await.0, 403);
    assert_eq!(h.get_as("not-a-key", &format!("/api/v1/projects/app/issues/{issue_a}/flags")).await.0, 401);
    // Row level security, not only the queries: each connection sees its own rows.
    for (sql, mine, theirs) in [
        ("SELECT count(*) FROM session_flags", 100, 500),
        ("SELECT count(*) FROM occurrence_flags", 12, 12),
        ("SELECT sum(sessions)::bigint FROM flag_exposure", 100, 500),
    ] {
        assert_eq!((h.count(sql).await, count_as(&h, b.tenant_id, sql).await), (mine, theirs), "{sql}");
    }
}

/// The investigation bundle keeps its byte budget when every event carries a full flag set and
/// every error a full recorder account (F7 + F10 sections), and what is cut last are the totals,
/// the flag verdict and the identifiers.
#[tokio::test]
async fn a_bundle_full_of_flags_and_recorder_accounts_still_fits_its_byte_budget() {
    let h = start().await;
    let key = h.a.ingest_key.clone();
    // 64 flags of the longest key and variant: one decides, the others are the same everywhere.
    let flags = |on: bool| {
        let mut f: Map<String, Value> =
            (1..64).map(|i| (format!("filler_{i:02}_{}", "k".repeat(54)), json!(format!("variant-{i:02}-{}", "abcdefgh".repeat(6))))).collect();
        f.insert("checkout_v2".into(), json!(if on { "on" } else { "off" }));
        Value::Object(f)
    };
    let recorder = json!({ "window_ms": 60000, "scope": "process",
                           "classes": (0..16).map(|i| (format!("class_{i:02}"), json!({ "count": 50, "bytes": 9000, "evicted": 7 }))).collect::<Map<_, _>>() });
    let mut events = Vec::new();
    for i in 0..100 {
        let session = Uuid::now_v7();
        let on = i < 40;
        events.push(session_start(session, &flags(on)));
        if on && i < 12 {
            for n in 0..30 {
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": format!("step.{n}"), "occurred_at": now_iso(),
                                    "session_id": session, "flags": flags(on),
                                    "attributes": { "argus_recorder": "breadcrumb", "detail": "y".repeat(500) } }));
            }
            let mut e = error("PAY", Some(session), &flags(on));
            e["recorder"] = recorder.clone();
            events.push(e);
        }
    }
    // ~9 KB of flags per event: small requests stay under the ingest body limit.
    for chunk in events.chunks(40) {
        send(&h, &key, R, chunk.to_vec()).await;
    }
    h.drain().await;
    let issue = issue_id(&h, "PAY").await;

    // The sections are really there in the untrimmed bundle.
    let full = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(full["data"]["flags"]["status"], "associated", "{}", full["data"]["flags"]);
    assert_eq!(full["data"]["samples"][0]["recorder"]["classes"].as_object().unwrap().len(), 16);
    let session = full["data"]["samples"][0]["session_id"].as_str().unwrap();
    let rows = h.get(&format!("/sessions/{session}/timeline")).await;
    assert_eq!(rows["data"]["events"][1]["flags"].as_object().map(Map::len), Some(64), "every row carries the whole set");
    // 30 rows of ~9 KB each: already the default 48 KB budget drops their flag copies.
    assert!(full["data"]["timeline_before_error"].as_array().unwrap().iter().all(|r| r.get("flags").is_none()));
    let impact = &full["data"]["impact"];
    assert_eq!((impact["occurrences"].as_i64(), impact["sessions"].as_i64()), (Some(12), Some(12)));

    for budget in [4096, 6144, 12288, 24576] {
        let small = h.get(&format!("/issues/{issue}/bundle?max_bytes={budget}")).await;
        let d = &small["data"];
        let size = serde_json::to_vec(d).unwrap().len();
        assert!(size <= budget, "{budget}: {size} bytes");
        assert_eq!(small["truncated"], true, "{budget}");
        assert!(warned(&small, "Bundle was trimmed to fit max_bytes"), "{budget}");
        // What survives every cut: the totals, the flag verdict, the issue and the sample's identity.
        assert_eq!((d["impact"]["occurrences"].as_i64(), d["impact"]["sessions"].as_i64()), (Some(12), Some(12)), "{budget}");
        assert_eq!(d["impact"]["unattributed"], impact["unattributed"], "{budget}");
        assert_eq!(d["flags"]["status"], "associated", "{budget}");
        assert_eq!(d["issue"]["id"].as_str(), Some(issue.as_str()), "{budget}");
        assert!(d["samples"][0]["event_id"].is_string(), "{budget}");
        // Coverage counts what was sent, not what the trimmer started from.
        let sent = |key: &str| d[key].as_array().map(|a| a.len() as u64);
        assert_eq!(small["coverage"]["timeline_events_included"].as_u64(), sent("timeline_before_error"), "{budget}");
        assert_eq!(small["coverage"]["samples_included"].as_u64(), sent("samples"), "{budget}");
    }
}
