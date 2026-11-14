//! G17 — subject deletion end to end, checked mechanically: every table of the schema is
//! scanned (as the cluster superuser, so row level security hides nothing) for the deleted
//! subject's id, its sessions and its event ids. A new table that keeps a subject's data after
//! deletion fails here without anyone having to remember to add it to a list.
//!
//! Also: data that arrives after the request (late offline uploads, old crash reports, retried
//! batches, events of the subject's sessions without a subject id), events still queued when the
//! deletion runs, the ingest/deletion race, and the deletion ledger across a restore from backup.
//!
//! Issue-level text (docs/adr/0034 §2): the scan also looks for the TEXT the subject's events
//! carried (a name the scrubber does not mask), so a title, culprit, fingerprint component or
//! alert payload built from them fails it; an issue shared with another person is titled from
//! that person's event afterwards, and the fingerprint hash does not change.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::triage::fake::FakeProvider;
use argus_server::triage::{Availability, PriceTable, TriageRuntime};
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use argus_worker::WorkerConfig;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

const DEFAULTS: fn() -> Value = || json!({ "release": "web@1.0.0", "environment": "production", "platform": "web" });

async fn start() -> Harness {
    let server = ServerConfig {
        ingest_rate_per_sec: 1e6,
        ingest_burst: 1e6,
        triage: Availability { provider_configured: true, prices: PriceTable::default() },
        ..Default::default()
    };
    let worker = WorkerConfig { triage: Some(TriageRuntime::new(FakeProvider::grounded(), PriceTable::default())), ..Default::default() };
    Harness::start_custom(server, worker).await
}

async fn drain_all(h: &Harness) {
    while h.drain().await != Default::default() {}
}

fn ago(secs: i64) -> String {
    (Utc::now() - Duration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn ev(kind: &str, name: Option<&str>, session: Option<Uuid>, subject: Option<&str>, extra: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "occurred_at": now_iso() });
    if let Some(n) = name {
        e["name"] = json!(n);
    }
    if let Some(s) = session {
        e["session_id"] = json!(s);
    }
    if let Some(s) = subject {
        e["subject_id"] = json!(s);
    }
    for (k, v) in extra.as_object().expect("object") {
        e[k] = v.clone();
    }
    e
}

/// Everything one person can leave behind in one web session plus the backend work it caused:
/// session with flags, a business flow that fails, an error (flags, trace, operation, message
/// naming the person), a native-style crash, a screen view without a subject id, and on the
/// server side a failing PostgreSQL call in the same trace plus a server error. `name` is a
/// person's name in free text (no scrubbing rule masks names). Returns the event ids sent.
fn person(subject: &str, name: &str, session: Uuid, code: &str) -> (Vec<Value>, Vec<Value>) {
    let operation = Uuid::now_v7();
    let trace = format!("{:032x}", u128::from_be_bytes(*Uuid::new_v4().as_bytes()));
    let flags = json!({ "checkout_v2": "on", "beta": true });
    let web = vec![
        ev("session", Some("session.start"), Some(session), Some(subject), json!({ "flags": flags })),
        ev(
            "domain",
            Some("checkout.started"),
            Some(session),
            Some(subject),
            json!({ "operation_id": operation, "attributes": { "operation_event": "start" } }),
        ),
        ev("domain", Some("screen.view"), Some(session), None, json!({ "attributes": { "screen": "cart" } })),
        ev(
            "error",
            None,
            Some(session),
            Some(subject),
            json!({ "error_code": code, "operation_id": operation, "trace_id": trace, "flags": flags,
                    "exception": { "handled": false, "values": [{ "type": "TypeError", "message": format!("checkout failed for {subject} [{code}]"),
                        "stack": { "format": "js", "frames": [{ "function": "pay", "file": format!("app:///src/{}.ts", code.to_lowercase()), "line": 4, "column": 2 }] } }] } }),
        ),
        ev(
            "domain",
            Some("checkout.failed"),
            Some(session),
            Some(subject),
            json!({ "operation_id": operation, "outcome": "error", "duration_ms": 1200, "error_code": code, "attributes": { "operation_event": "result" } }),
        ),
        ev(
            "crash",
            None,
            Some(session),
            Some(subject),
            json!({ "exception": { "values": [{ "type": "SIGSEGV", "message": format!("segfault near {subject} in the profile of {name}") }] },
                    "crash_context": { "context_revision": 1, "installation_id": Uuid::now_v7(), "collector_report_id": "r-1", "uncertain": true } }),
        ),
    ];
    let runtime = Uuid::now_v7();
    let server = vec![
        ev(
            "span",
            Some("POST /api/checkout"),
            None,
            Some(subject),
            json!({ "trace_id": trace, "span_id": "00000000000a0001", "duration_ms": 900, "outcome": "error",
            "runtime_id": runtime, "sequence": 1, "span": { "kind": "server", "status": "error" } }),
        ),
        ev(
            "span",
            Some("postgresql SELECT offers"),
            None,
            Some(subject),
            json!({ "trace_id": trace, "span_id": "00000000000a0002", "parent_span_id": "00000000000a0001",
            "duration_ms": 800, "outcome": "timeout", "error_code": "57014", "level": "warning", "runtime_id": runtime, "sequence": 2,
            "span": { "kind": "client", "status": "error" },
            "attributes": { "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["offers"], "db.statement_shape": "SELECT … FROM \"offers\" WHERE \"offers\".\"id\" = ?" } }),
        ),
        ev(
            "error",
            None,
            None,
            Some(subject),
            json!({ "trace_id": trace, "span_id": "00000000000a0001", "runtime_id": runtime, "sequence": 3, "error_code": format!("{code}_API"),
            "exception": { "handled": false, "values": [{ "type": "QueryTimeout", "message": format!("statement timeout loading the offers of {name}") }] } }),
        ),
    ];
    (web, server)
}

fn ids(events: &[Value]) -> Vec<String> {
    events.iter().map(|e| e["event_id"].as_str().expect("event id").to_string()).collect()
}

async fn delete_answer(h: &Harness, subject: &str) -> Value {
    let res =
        h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.admin_key).json(&json!({ "subject_id": subject })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.json::<Value>().await.unwrap()
}

async fn delete(h: &Harness, subject: &str) -> String {
    delete_answer(h, subject).await["data"]["request_id"].as_str().unwrap().to_string()
}

async fn issue_of(h: &Harness, event_id: &str) -> Uuid {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query_scalar("SELECT issue_id FROM error_events WHERE event_id = $1::uuid").bind(event_id).fetch_one(&mut *tx).await.unwrap()
}

async fn fingerprints(h: &Harness) -> Vec<(String, Uuid)> {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query("SELECT fingerprint, issue_id FROM issue_fingerprints ORDER BY fingerprint")
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// Rows per table (whole row as text) that contain any of `needles`. Scans every ordinary and
/// partitioned table of the public schema as the superuser: no table is skipped, RLS hides nothing.
async fn survivors(owner_url: &str, needles: &[String]) -> BTreeMap<String, i64> {
    let mut conn = PgConnection::connect(owner_url).await.unwrap();
    let tables: Vec<String> = sqlx::query(
        "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    assert!(tables.len() > 50, "the scan must see the whole schema, saw {tables:?}");
    let patterns: Vec<String> = needles.iter().map(|n| format!("%{n}%")).collect();
    let mut out = BTreeMap::new();
    for t in tables {
        let n: i64 = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {t} x WHERE x::text LIKE ANY($1)")))
            .bind(&patterns)
            .fetch_one(&mut conn)
            .await
            .unwrap()
            .get(0);
        if n > 0 {
            out.insert(t, n);
        }
    }
    out
}

/// Where a deleted subject may still be named after the deletion, and why. Anything else is a
/// leak. `KNOWN_OPEN` are findings of G17 that need a design decision (see the report): they are
/// listed so that a change in them (fixed or grown) is noticed, not to bless them.
const LEDGER: &[(&str, &str)] = &[
    ("subject_tombstones", "the tombstone that refuses late uploads (expires after 30 days)"),
    ("deletion_requests", "the deletion ledger a restore re-applies"),
    ("event_dedup", "opaque event ids only, so a retried batch stays a duplicate (8 days)"),
    ("processing_ledger", "opaque event ids only: exactly-once bookkeeping of processed events"),
];
/// Closed 2026-11-14 (docs/adr/0034 §2): issue titles, culprits, fingerprint components and stored
/// alert payloads are cleaned with the subject's events. Kept as an empty list so that a new
/// exception has to be argued here.
const KNOWN_OPEN: &[(&str, &str)] = &[];

fn unexpected(found: &BTreeMap<String, i64>) -> Vec<String> {
    found.keys().filter(|t| !LEDGER.iter().chain(KNOWN_OPEN).any(|(name, _)| name == t)).cloned().collect()
}

#[tokio::test]
async fn a_deleted_subject_leaves_nothing_in_any_table_but_the_ledger() {
    let h = start().await;
    let (url, _seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "all", "trigger": "new_issue", "webhook_url": url, "min_level": "debug" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/triage"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "enabled": true, "monthly_budget_usd_cents": 500 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());

    let victim = "victim-delzq-person";
    let bystander = "bystander-delzq-person";
    let (victim_name, bystander_name) = ("Zeynep Kayaoglu", "Mehmet Demirtas");
    let (vs, bs) = (Uuid::now_v7(), Uuid::now_v7());
    let (vweb, vserver) = person(victim, victim_name, vs, "PAYFAIL");
    let (bweb, bserver) = person(bystander, bystander_name, bs, "PAYFAIL");
    for (events, defaults) in [
        (vweb.clone(), DEFAULTS()),
        (vserver.clone(), json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" })),
        (bweb.clone(), DEFAULTS()),
        (bserver.clone(), json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" })),
    ] {
        let body = h.ingest(events, defaults).await;
        let refused: Vec<&Value> = body["results"].as_array().unwrap().iter().filter(|r| r["status"] != "accepted").collect();
        assert!(refused.is_empty(), "{refused:?}");
    }
    drain_all(&h).await;
    // Flows are folded by the sweep; a second drain after it picks up what it queued.
    drain_all(&h).await;

    let mut needles: Vec<String> = vec![victim.to_string(), vs.to_string(), victim_name.to_string()];
    needles.extend(ids(&vweb));
    needles.extend(ids(&vserver));
    let before = survivors(&h.owner_url, &needles).await;
    // The scenario reached the derived tables and the issue-level text, or the scan proves nothing.
    for t in [
        "events",
        "error_events",
        "issue_occurrences",
        "sessions",
        "session_flags",
        "occurrence_flags",
        "flow_runs",
        "triage_runs",
        "issues",
        "issue_fingerprints",
        "alert_deliveries",
    ] {
        assert!(before.contains_key(t), "scenario did not reach {t}: {before:?}");
    }
    // The web error is ONE issue for both people (same type, frames, platform); the victim's
    // event came first, so its title names the victim.
    let shared = issue_of(&h, &ids(&bweb)[3]).await;
    assert_eq!(shared, issue_of(&h, &ids(&vweb)[3]).await, "both web errors group into one issue");
    let fingerprints_before = fingerprints(&h).await;

    let answer = delete_answer(&h, victim).await;
    assert!(answer["data"]["already_sent"].as_str().unwrap().contains("cannot be recalled"), "{answer}");
    drain_all(&h).await;

    let after = survivors(&h.owner_url, &needles).await;
    assert_eq!(unexpected(&after), Vec::<String>::new(), "the deleted subject survives in {after:?}");
    for (t, _) in KNOWN_OPEN {
        assert!(after.contains_key(*t), "{t} no longer holds the subject: update KNOWN_OPEN and the report. {after:?}");
    }
    // The shared issue is titled from the bystander's remaining event; grouping is unchanged:
    // every fingerprint hash is still there, and a new event of the victim's crash fingerprint
    // shape would still find its issue.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let title: String = sqlx::query_scalar("SELECT title FROM issues WHERE id = $1").bind(shared).fetch_one(&mut *tx).await.unwrap();
    drop(tx);
    assert!(title.contains(bystander), "the shared issue is re-titled from the remaining event: {title}");
    assert_eq!(fingerprints(&h).await, fingerprints_before, "fingerprint hashes are never changed by a deletion");
    // The issues of the victim alone (their crash and server error: other messages than the
    // bystander's) keep a neutral title; nobody's events remain in them.
    assert!(h.count("SELECT count(*) FROM issues WHERE title LIKE '%: [deleted]' AND occurrence_count = 0").await >= 2);
    let (_, rule_deliveries) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    assert!(!rule_deliveries.to_string().contains(victim_name), "{rule_deliveries}");

    // The bystander's data is untouched.
    let mut bneedles: Vec<String> = vec![bystander.to_string(), bs.to_string()];
    bneedles.extend(ids(&bweb));
    let kept = survivors(&h.owner_url, &bneedles).await;
    for t in ["events", "error_events", "issue_occurrences", "sessions"] {
        assert!(kept.contains_key(t), "the bystander lost {t}: {kept:?}");
    }

    // Reads: the subject's event, session and timeline are gone from the API.
    let (s, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/events/{}", ids(&vweb)[3])).await;
    assert_eq!(s, 404);
    let (_, tl) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/sessions/{vs}/timeline")).await;
    assert!(!tl.to_string().contains(victim), "{tl}");
}

#[tokio::test]
async fn events_queued_at_deletion_time_are_deleted_too() {
    let h = start().await;
    let victim = "victim-queued-person";
    let session = Uuid::now_v7();
    let (web, server) = person(victim, "Queued Person", session, "QUEUED");
    h.ingest(web.clone(), DEFAULTS()).await;
    h.ingest(server.clone(), json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" })).await;
    // Nothing processed yet: the deletion job and the processing jobs share the queue.
    delete(&h, victim).await;
    drain_all(&h).await;
    drain_all(&h).await;
    let mut needles = vec![victim.to_string(), session.to_string()];
    needles.extend(ids(&web));
    needles.extend(ids(&server));
    let after = survivors(&h.owner_url, &needles).await;
    let leaked = unexpected(&after);
    assert_eq!(leaked, Vec::<String>::new(), "{after:?}");
}

#[tokio::test]
async fn data_arriving_after_the_deletion_does_not_bring_the_person_back() {
    let h = start().await;
    let victim = "victim-late-person";
    let session = Uuid::now_v7();
    let first = ev("error", None, Some(session), Some(victim), json!({ "exception": { "values": [{ "type": "Error", "message": "first" }] } }));
    let first_id = first["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![first.clone()], DEFAULTS()).await;
    drain_all(&h).await;
    delete(&h, victim).await;
    drain_all(&h).await;

    let status =
        |body: &Value, i: usize| (body["results"][i]["status"].as_str().unwrap().to_string(), body["results"][i]["reason"].as_str().map(str::to_string));
    let rejected_deleted = (String::from("rejected"), Some(String::from("subject_deleted")));

    // 1. A phone offline for days uploads the person's old events (occurred before the request).
    let mut old = ev("domain", Some("cart.opened"), Some(session), Some(victim), json!({}));
    old["occurred_at"] = json!(ago(3 * 86_400));
    // 2. A native crash report from before the deletion, read back at the next launch.
    let mut crash = ev("crash", None, Some(Uuid::now_v7()), Some(victim), json!({ "exception": { "values": [{ "type": "SIGABRT", "message": "abort" }] } }));
    crash["occurred_at"] = json!(ago(86_400));
    let body = h.ingest(vec![old, crash], DEFAULTS()).await;
    assert_eq!(status(&body, 0), rejected_deleted);
    assert_eq!(status(&body, 1), rejected_deleted);

    // 3. The SDK retries the very batch that was delivered before the deletion (lost ACK).
    let body = h.ingest(vec![first.clone()], DEFAULTS()).await;
    assert_eq!(status(&body, 0), rejected_deleted, "a retried event of the subject is refused");
    // ... and the same event id without the subject id is a duplicate (dedup outlives the data), never stored again.
    let mut anonymous = first.clone();
    anonymous.as_object_mut().unwrap().remove("subject_id");
    let body = h.ingest(vec![anonymous], DEFAULTS()).await;
    assert_eq!(status(&body, 0).0, "duplicate");
    drain_all(&h).await;
    let (s, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/events/{first_id}")).await;
    assert_eq!(s, 404);

    // 4. New events of the deleted session without a subject id: the session is no longer known
    //    to belong to anyone, so they are stored as anonymous activity (documented, see report).
    let body = h.ingest(vec![ev("domain", Some("screen.view"), Some(session), None, json!({}))], DEFAULTS()).await;
    assert_eq!(status(&body, 0).0, "accepted");
    drain_all(&h).await;
    let after = survivors(&h.owner_url, &[victim.to_string()]).await;
    let leaked = unexpected(&after);
    assert_eq!(leaked, Vec::<String>::new(), "{after:?}");
}

/// A flood alert names the subject whose events tripped a cap, and the flood counters keep a row
/// per subject: both are cleaned by the subject's deletion (docs/adr/0034 §1–2), while the
/// project's own counts stay.
#[tokio::test]
async fn a_deleted_subject_is_cleaned_from_flood_alerts_and_counters() {
    let h = start().await;
    let (url, _seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "all", "trigger": "new_issue", "webhook_url": url, "min_level": "debug" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/ingest"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "flood": { "subject_new_issues_per_hour": 1 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let victim = "victim-flood-person";
    let errors: Vec<Value> = (0..3)
        .map(|i| {
            ev(
                "error",
                None,
                None,
                Some(victim),
                json!({ "fingerprint": [format!("flood-{i}")], "exception": { "values": [{ "type": "E", "message": format!("x{i}") }] } }),
            )
        })
        .collect();
    h.ingest(errors.clone(), DEFAULTS()).await;
    drain_all(&h).await;
    let mut needles = vec![victim.to_string()];
    needles.extend(ids(&errors));
    let before = survivors(&h.owner_url, &needles).await;
    for t in ["flood_windows", "alert_deliveries"] {
        assert!(before.contains_key(t), "the flood did not name the subject in {t}: {before:?}");
    }
    delete(&h, victim).await;
    drain_all(&h).await;
    let after = survivors(&h.owner_url, &needles).await;
    assert_eq!(unexpected(&after), Vec::<String>::new(), "{after:?}");
    assert_eq!(h.count("SELECT new_issues::bigint FROM flood_windows WHERE subject_id = ''").await, 1, "the project's own count stays");
}

/// Grouping v2 (docs/adr/0035): its stack fingerprints carry the message template, and a v1
/// issue's lineage spans two versions — the v1 issue a v2 fingerprint continues, and the issue
/// split from it. A deleted subject's text goes from both sides and from every fingerprint only
/// their events had; titles are derived again with each remaining event's own version; no hash
/// changes.
#[tokio::test]
async fn a_deleted_subject_is_cleaned_from_v2_fingerprints_continued_and_split_issues() {
    let h = start().await;
    let set_version = |v: i32| {
        h.http.put(h.url("/api/v1/projects/app/settings/grouping")).bearer_auth(&h.a.admin_key).json(&json!({ "version": v, "reason": "deletion test" })).send()
    };
    assert_eq!(set_version(1).await.unwrap().status(), 200);
    let (victim, name, bystander) = ("victim-gv2zq-person", "Zeynepgvzq", "bystander-gv2zq-person");
    // An error thrown in one named function; the message names the person (free text).
    let thrown = |subject: &str, message: String| {
        ev(
            "error",
            None,
            None,
            Some(subject),
            json!({ "exception": { "handled": true, "values": [{ "type": "Error", "message": message,
            "stack": { "format": "js", "frames": [{ "function": "submitOffer", "file": "/srv/api/src/offer/submit.ts", "line": 42, "in_app": true }] } }] } }),
        )
    };
    let defaults = || json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" });
    let mut sent = Vec::new();
    let mut send = async |e: Value| {
        sent.push(e.clone());
        h.ingest(vec![e], defaults()).await;
        drain_all(&h).await;
    };
    // v1: the victim opens P (titled with their name), the bystander's other failure joins it.
    let a = thrown(victim, format!("Offer limit reached for {name}"));
    send(a.clone()).await;
    send(thrown(bystander, "Offer limit reached for a guest".into())).await;
    let p = issue_of(&h, a["event_id"].as_str().unwrap()).await;
    assert_eq!(set_version(2).await.unwrap().status(), 200);
    // v2: the victim's next failure splits out of P; the same failure as P's first continues P
    // under a v2 fingerprint whose components name the person; the bystander's splits too.
    let b = thrown(victim, format!("Payment refused for {name}"));
    let c = thrown(victim, format!("Offer limit reached for {name}"));
    let d = thrown(bystander, "Offer limit reached for a guest".into());
    for e in [b.clone(), c.clone(), d.clone()] {
        send(e).await;
    }
    let (s_victim, s_bystander) = (issue_of(&h, b["event_id"].as_str().unwrap()).await, issue_of(&h, d["event_id"].as_str().unwrap()).await);
    assert_eq!(issue_of(&h, c["event_id"].as_str().unwrap()).await, p);
    assert!(s_victim != p && s_bystander != p && s_victim != s_bystander);
    assert_eq!(h.count("SELECT count(*) FROM issues WHERE predecessor_id IS NOT NULL").await, 2);

    let mut needles = vec![victim.to_string(), name.to_string()];
    needles.extend(ids(&sent[..1]));
    needles.extend(ids(&[b.clone(), c.clone()]));
    let before = survivors(&h.owner_url, &needles).await;
    for t in ["issues", "issue_fingerprints"] {
        assert!(before.contains_key(t), "the scenario did not put the person into {t}: {before:?}");
    }
    let fingerprints_before = fingerprints(&h).await;
    delete(&h, victim).await;
    drain_all(&h).await;

    let after = survivors(&h.owner_url, &needles).await;
    assert_eq!(unexpected(&after), Vec::<String>::new(), "the deleted subject survives in {after:?}");
    assert_eq!(fingerprints(&h).await, fingerprints_before, "fingerprint hashes are never changed by a deletion");
    // Both sides of the lineage: P is titled from the bystander's remaining v1 event, the
    // victim's split is neutral, and the issue API shows the links with clean text.
    let detail = h.get(&format!("/issues/{s_victim}")).await["data"].clone();
    assert_eq!(detail["predecessor"]["id"].as_str(), Some(p.to_string().as_str()));
    assert_eq!(detail["title"], "Error: [deleted]");
    let old = h.get(&format!("/issues/{p}")).await["data"].clone();
    assert!(old["title"].as_str().unwrap().contains("a guest"), "{}", old["title"]);
    assert!(!old.to_string().contains(name) && !detail.to_string().contains(name), "{old} {detail}");
    // The bystander's later event still finds its issue.
    let again = thrown(bystander, "Offer limit reached for a guest".into());
    h.ingest(vec![again.clone()], defaults()).await;
    drain_all(&h).await;
    assert_eq!(issue_of(&h, again["event_id"].as_str().unwrap()).await, s_bystander);
}

/// The tombstone must outlive every path by which an old event can still be accepted: the
/// client-side age limit plus the tolerated future clock skew.
#[test]
fn the_tombstone_outlives_the_oldest_event_ingest_accepts() {
    let tombstone = argus_storage_postgres::maintenance::Retention::default().tombstone_days;
    let accepted_age_days = argus_domain::limits::MAX_EVENT_AGE_DAYS + (argus_domain::limits::MAX_FUTURE_SKEW_HOURS + 23) / 24;
    assert!(tombstone > accepted_age_days, "tombstones ({tombstone} d) must outlive the oldest accepted event ({accepted_age_days} d)");
    assert!(tombstone > argus_domain::limits::DEDUP_RETENTION_DAYS);
}

/// An ingest transaction that checked the tombstones before a deletion request committed, and
/// commits after the deletion job ran, must not leave the person's event behind: the request
/// waits for in-flight ingest of that subject (and ingest for a pending request), so the
/// deletion job always sees what ingest stored.
#[tokio::test]
async fn an_ingest_in_flight_during_the_deletion_request_cannot_outlive_it() {
    use argus_storage_postgres::ingest as store;
    let h = start().await;
    let victim = "victim-race-person";
    let raw = ev("error", None, Some(Uuid::now_v7()), Some(victim), json!({ "exception": { "values": [{ "type": "Error", "message": "racing" }] } }));
    let prepared = argus_domain::validate::prepare_event(raw, None, Utc::now()).expect("valid event");

    // The ingest transaction, as `POST /v1/events` runs it: tombstone check, then the insert.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    assert!(store::tombstoned_subjects(&mut tx, h.a.project_id, &[victim.to_string()]).await.unwrap().is_empty());
    store::insert_batch(&mut tx, h.a.tenant_id, h.a.project_id, Utc::now(), &[prepared]).await.unwrap();

    // Meanwhile the deletion is requested and its job runs.
    let (http, url, key, worker) = (h.http.clone(), h.url("/api/v1/projects/app/subjects/delete"), h.a.admin_key.clone(), h.worker.clone());
    let deletion = tokio::spawn(async move {
        let res = http.post(url).bearer_auth(key).json(&json!({ "subject_id": victim })).send().await.unwrap();
        assert_eq!(res.status(), 200);
        while worker.drain(200).await.unwrap() != Default::default() {}
    });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    tx.commit().await.unwrap();
    deletion.await.unwrap();
    drain_all(&h).await;

    let after = survivors(&h.owner_url, &[victim.to_string()]).await;
    let leaked = unexpected(&after);
    assert_eq!(leaked, Vec::<String>::new(), "an event stored concurrently with the deletion survived: {after:?}");
}

/// The deletion ledger across a restore from backup (docs/operations.md "Rollback" / "Restore"):
/// a backup taken before a deletion comes back with the person's data; the deletion requests made
/// since are exported from the old database with `export_deletions_since` and re-applied with
/// `replay_deletions` (both in deploy/install.sh, read from there so the test runs exactly the
/// installer's SQL), and the worker then deletes the data again. The backup is a template copy
/// of the database (the rows pg_dump / pg_restore carry; the dump format itself is covered by
/// install-test.yml).
#[tokio::test]
async fn a_restore_from_a_backup_taken_before_a_deletion_does_not_bring_the_person_back() {
    use argus_storage_postgres::{Db, ingest as store, jobs, maintenance, migrate};
    let h = start().await; // sets up the cluster roles; its own database is not used below
    let installer = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/install.sh")).unwrap();
    let export_sql = {
        let f = installer.split("export_deletions_since() {").nth(1).unwrap();
        let start = f.find("\\copy (").unwrap() + "\\copy (".len();
        let end = f.find(") TO STDOUT").unwrap();
        f[start..end].to_string()
    };
    let replay_sql = {
        let f = installer.split("replay_deletions() {").nth(1).unwrap().split("\n}\n").next().unwrap();
        let after = f.split("'\\.' \\").nth(1).unwrap();
        // The printf arguments: one double-quoted SQL line each, up to COMMIT.
        let lines: Vec<String> = after
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('"'))
            .map(|l| l.trim_end_matches('\\').trim().trim_matches('"').to_string())
            .take_while(|l| l != "COMMIT;")
            .collect();
        assert!(lines.iter().any(|l| l.contains("subject_tombstones")) && lines.iter().any(|l| l.contains("delete_subject")), "{lines:?}");
        lines.join("\n")
    };

    let base = h.owner_url.rsplit_once('/').unwrap().0.to_string();
    let app_base = h.app_url.rsplit_once('/').unwrap().0.to_string();
    let suffix = Uuid::new_v4().simple().to_string();
    let (live, backup) = (format!("argus_t_live_{suffix}"), format!("argus_t_bak_{suffix}"));
    let mut su = PgConnection::connect(&argus_e2e::admin_url()).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {live}"))).execute(&mut su).await.unwrap();
    migrate::run(&format!("{base}/{live}")).await.unwrap();

    let victim = "victim-restore-person";
    let session = Uuid::now_v7();
    let worker_for = |db: &Db| argus_worker::Worker::new(db.clone(), h.blobs.clone(), WorkerConfig { owner: "restore-worker".into(), ..Default::default() });
    let drain = |w: std::sync::Arc<argus_worker::Worker>| async move { while w.drain(200).await.unwrap() != Default::default() {} };

    let db = Db::connect(&format!("{app_base}/{live}"), 8).await.unwrap();
    let tenant = db.create_tenant("t").await.unwrap();
    let project = db.create_project(tenant, "app", "app").await.unwrap().id;
    let events: Vec<_> = [
        ev("error", None, Some(session), Some(victim), json!({ "exception": { "values": [{ "type": "Error", "message": format!("failed for {victim}") }] } })),
        ev("domain", Some("screen.view"), Some(session), None, json!({})),
    ]
    .into_iter()
    .map(|raw| argus_domain::validate::prepare_event(raw, None, Utc::now()).unwrap())
    .collect();
    let mut tx = db.tenant_tx(tenant).await.unwrap();
    store::insert_batch(&mut tx, tenant, project, Utc::now(), &events).await.unwrap();
    tx.commit().await.unwrap();
    drain(worker_for(&db)).await;
    db.pool().close().await;

    // Nightly backup, taken before the deletion.
    let backup_taken = Utc::now();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {backup} TEMPLATE {live}"))).execute(&mut su).await.unwrap();

    // The deletion, as `POST …/subjects/delete` does it, and its job.
    let db = Db::connect(&format!("{app_base}/{live}"), 8).await.unwrap();
    let mut tx = db.tenant_tx(tenant).await.unwrap();
    let request = maintenance::request_subject_deletion(&mut tx, tenant, project, victim, "key:test", 30).await.unwrap();
    jobs::enqueue(&mut tx, tenant, Some(project), jobs::KIND_DELETE_SUBJECT, json!({ "request_id": request, "subject_id": victim }), None).await.unwrap();
    tx.commit().await.unwrap();
    drain(worker_for(&db)).await;
    db.pool().close().await;

    // The machine is restored from the backup; the old database is still readable.
    let mut old = PgConnection::connect(&format!("{base}/{live}")).await.unwrap();
    let since = backup_taken.to_rfc3339();
    let exported = sqlx::query(sqlx::AssertSqlSafe(export_sql.replace("'$1'", &format!("'{since}'")))).fetch_all(&mut old).await.unwrap();
    assert_eq!(exported.len(), 1, "the deletion made after the backup is exported");
    let before = survivors(&format!("{base}/{backup}"), &[victim.to_string()]).await;
    assert!(before.contains_key("events"), "the backup holds the person: {before:?}");
    let mut restored = PgConnection::connect(&format!("{base}/{backup}")).await.unwrap();
    let mut tx = restored.begin().await.unwrap();
    sqlx::raw_sql("CREATE TEMP TABLE replay (id uuid, tenant_id uuid, project_id uuid, subject_id text, requested_by text, expires_at timestamptz)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for row in &exported {
        sqlx::query("INSERT INTO replay VALUES ($1, $2, $3, $4, $5, $6)")
            .bind(row.get::<Uuid, _>(0))
            .bind(row.get::<Uuid, _>(1))
            .bind(row.get::<Uuid, _>(2))
            .bind(row.get::<String, _>(3))
            .bind(row.get::<Option<String>, _>(4))
            .bind(row.get::<chrono::DateTime<Utc>, _>(5))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(replay_sql)).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let db = Db::connect(&format!("{app_base}/{backup}"), 8).await.unwrap();
    drain(worker_for(&db)).await;
    db.pool().close().await;

    let after = survivors(&format!("{base}/{backup}"), &[victim.to_string(), session.to_string()]).await;
    let leaked = unexpected(&after);
    assert_eq!(leaked, Vec::<String>::new(), "the restored database brought the person back: {after:?}");
    assert!(after.contains_key("subject_tombstones") && after.contains_key("deletion_requests"), "the ledger is restored: {after:?}");
    drop((old, restored));
    for d in [live, backup] {
        let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS {d} WITH (FORCE)"))).execute(&mut su).await;
    }
}
