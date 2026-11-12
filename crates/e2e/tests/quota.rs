//! Per-project ingest quotas and server-side sampling (P2.5 B2): a flood is cut at the limit,
//! errors keep flowing, every dropped event is answered and counted, and other tenants are
//! untouched.
//!
//! Quota windows are wall-clock minutes, so every count is asserted within ONE batch (one
//! receive time); assertions across batches only rely on settings, never on a shared window.

use argus_e2e::{Harness, now_iso};
use serde_json::{Value, json};
use uuid::Uuid;

fn event(kind: &str, name: &str, extra: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": now_iso(), "platform": "node" });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn error(kind: &str) -> Value {
    event(kind, "boom", json!({ "exception": { "handled": false, "mechanism": "node_uncaught", "values": [{ "type": "Error", "message": "boom" }] } }))
}

fn many(n: usize, kind: &str, name: &str) -> Vec<Value> {
    (0..n).map(|_| event(kind, name, json!({}))).collect()
}

async fn put_settings(h: &Harness, key: &str, body: Value) -> (u16, Value) {
    let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(key).json(&body).send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

async fn configure(h: &Harness, body: Value) {
    let (status, res) = put_settings(h, &h.a.admin_key, body).await;
    assert_eq!(status, 200, "{res}");
}

/// (status, reason) of every result, in batch order.
fn outcomes(res: &Value) -> Vec<(String, Option<String>)> {
    res["results"].as_array().unwrap().iter().map(|r| (r["status"].as_str().unwrap().to_string(), r["reason"].as_str().map(str::to_string))).collect()
}

fn count(res: &Value, range: std::ops::Range<usize>, status: &str, reason: Option<&str>) -> usize {
    outcomes(res)[range].iter().filter(|(s, r)| s == status && r.as_deref() == reason).count()
}

async fn metrics(h: &Harness) -> String {
    h.http.get(h.url("/metrics")).send().await.unwrap().text().await.unwrap()
}

#[tokio::test]
async fn flood_is_cut_at_the_limit_errors_pass_and_every_drop_is_counted() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;

    // Defaults: nothing configured, nothing limited.
    let defaults = h.get("/settings/ingest").await;
    assert_eq!(defaults["data"]["unlimited"], true);
    assert_eq!(defaults["data"]["settings"]["max_events_per_minute"], Value::Null);
    assert_eq!(h.ingest(many(150, "domain", "x"), json!({})).await["results"].as_array().unwrap().iter().filter(|r| r["status"] == "accepted").count(), 150);

    // Only an admin key may change settings; a bad body is refused as a whole.
    assert_eq!(put_settings(&h, &h.a.read_key, json!({ "max_events_per_minute": 10 })).await.0, 403);
    for bad in [json!({ "max_events_per_minut": 10 }), json!({ "sample_rates": { "error": 0.5 } }), json!({ "max_errors_per_minute": 0 })] {
        let (status, res) = put_settings(&h, &h.a.admin_key, bad).await;
        assert_eq!((status, res["error"]["code"].as_str()), (400, Some("invalid_settings")), "{res}");
    }
    assert_eq!(h.get("/settings/ingest").await["data"]["unlimited"], true, "a refused update changes nothing");

    let (status, res) =
        put_settings(&h, &h.a.admin_key, json!({ "max_events_per_minute": 10, "max_errors_per_minute": 5, "max_per_kind_per_minute": { "network": 3 } })).await;
    assert_eq!(status, 200, "{res}");
    assert!(res["warnings"][0].as_str().unwrap().contains("per server process"));
    let stored = h.get("/settings/ingest").await;
    assert_eq!(
        stored["data"]["settings"],
        json!({ "max_events_per_minute": 10, "max_errors_per_minute": 5, "max_per_kind_per_minute": { "network": 3 }, "sample_rates": {} })
    );
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'project.ingest_settings.update'").await, 1);

    // One batch: 30 domain + 10 network + 8 errors + crash + check-in + SDK health + 6 spans.
    let mut events = many(30, "domain", "offer.viewed");
    events.extend(many(10, "network", "http.client"));
    events.extend((0..8).map(|_| error("error")));
    events.push(error("crash"));
    events.push(event("health", "argus.monitor.checkin", json!({ "attributes": { "monitor": "nightly", "status": "ok" } })));
    events.push(event("health", "sdk.health", json!({ "attributes": { "queue_depth": 0, "dropped": {} } })));
    events.extend(many(6, "span", "db.query").into_iter().map(|mut s| {
        s["trace_id"] = json!("0af7651916cd43dd8448eb211c80319c");
        s["span_id"] = json!(format!("{:016x}", rand_u64()));
        s["span"] = json!({ "kind": "internal", "start": now_iso(), "status": "ok" });
        s
    }));
    let before = h.count("SELECT count(*) FROM events").await;
    let res = h.ingest(events.clone(), json!({})).await;
    let quota = Some("quota_exceeded");

    // The shared telemetry budget (10) went to the first 10 domain events; spans came too late.
    assert_eq!(count(&res, 0..10, "accepted", None), 10, "{res}");
    assert_eq!(count(&res, 10..30, "rejected", quota), 20);
    assert_eq!(res["results"][10]["detail"], "project limit of 10 telemetry events per minute reached");
    // network has its own limit and did not need the shared budget
    assert_eq!(count(&res, 30..33, "accepted", None), 3);
    assert_eq!(count(&res, 33..40, "rejected", quota), 7);
    assert_eq!(res["results"][33]["detail"], "project limit of 3 network events per minute reached");
    // errors: untouched by the telemetry flood, cut only by their own valve; the crash passes
    assert_eq!(count(&res, 40..45, "accepted", None), 5);
    assert_eq!(count(&res, 45..48, "rejected", quota), 3);
    assert_eq!(res["results"][45]["detail"], "project limit of 5 error events per minute reached");
    assert_eq!(count(&res, 48..51, "accepted", None), 3, "crash, monitor check-in and SDK health are never dropped: {res}");
    assert_eq!(count(&res, 51..57, "rejected", quota), 6);
    assert_eq!(res["results"].as_array().unwrap().len(), 57);
    assert_eq!(h.count("SELECT count(*) FROM events").await - before, 10 + 3 + 5 + 3, "dropped events are not stored");

    // Visible through the API …
    let drops = h.get("/stats/ingest-drops?hours=1").await;
    assert_eq!(drops["data"]["total"], 36, "{drops}");
    assert_eq!(drops["data"]["by_reason"], json!({ "quota_exceeded": 36 }));
    let by_kind = |kind: &str| drops["data"]["by_kind"].as_array().unwrap().iter().find(|r| r["kind"] == kind).map(|r| r["count"].clone());
    assert_eq!((by_kind("domain"), by_kind("network"), by_kind("error"), by_kind("span")), (Some(json!(20)), Some(json!(7)), Some(json!(3)), Some(json!(6))));
    assert_eq!(by_kind("crash"), None);
    assert_eq!(drops["data"]["series"][0]["count"], 36);
    assert_eq!(drops["coverage"]["resolution"], "minute");
    assert_eq!(h.get("/health/sdk?hours=1").await["data"]["server"]["ingest_drops"]["total"], 36);
    // … persisted (survives a restart) …
    assert_eq!(h.count("SELECT sum(count)::bigint FROM ingest_drops").await, 36);
    // … and in Prometheus, per project / kind / reason.
    let text = metrics(&h).await;
    let project = h.a.project_id;
    for (kind, n) in [("domain", 20), ("network", 7), ("error", 3), ("span", 6)] {
        let line = format!("argus_ingest_dropped_events_total{{project=\"{project}\",kind=\"{kind}\",reason=\"quota_exceeded\"}} {n}");
        assert!(text.contains(&line), "missing {line:?} in:\n{text}");
    }
    assert!(text.contains("argus_ingest_events_total{result=\"rejected\",reason=\"quota_exceeded\"} 36"), "{text}");

    // A retry of the same batch stores nothing new and counts the dropped events again as dropped:
    // kept events are duplicates (or over quota in the same minute), never accepted twice.
    let retry = h.ingest(events, json!({})).await;
    assert!(outcomes(&retry).iter().all(|(s, _)| s != "accepted" && s != "retryable"), "{retry}");
    assert_eq!(h.count("SELECT count(*) FROM events").await - before, 21);

    // Another tenant is neither limited nor shown these numbers.
    let (status, res_b) = h.ingest_as(&b.ingest_key, many(120, "domain", "x"), json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(count(&res_b, 0..120, "accepted", None), 120);
    let (status, drops_b) = h.get_as(&b.read_key, "/api/v1/projects/other/stats/ingest-drops?hours=1").await;
    assert_eq!((status, &drops_b["data"]["total"]), (200, &json!(0)), "{drops_b}");
    assert_eq!(h.get_as(&b.read_key, "/api/v1/projects/other/settings/ingest").await.1["data"]["unlimited"], true);
    for path in ["/api/v1/projects/app/stats/ingest-drops", "/api/v1/projects/app/settings/ingest"] {
        assert_eq!(h.get_as(&b.read_key, path).await.0, 404, "tenant B must not see tenant A's {path}");
    }
    let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&b.admin_key).json(&json!({})).send().await.unwrap();
    assert_eq!(res.status(), 404);
    assert!(!metrics(&h).await.contains(&format!("project=\"{}\"", b.project_id)));
}

fn rand_u64() -> u64 {
    Uuid::new_v4().as_u128() as u64
}

#[tokio::test]
async fn settings_changes_take_effect_and_sampling_keeps_sessions_whole() {
    let h = Harness::start().await;

    configure(&h, json!({ "max_events_per_minute": 0 })).await;
    let res = h.ingest(many(20, "domain", "x").into_iter().chain([error("error")]).collect(), json!({})).await;
    assert_eq!(count(&res, 0..20, "rejected", Some("quota_exceeded")), 20, "{res}");
    assert_eq!(count(&res, 20..21, "accepted", None), 1, "errors are outside the telemetry limit");

    // Raised: the very next batch gets through (this server applies a change at once).
    configure(&h, json!({ "max_events_per_minute": 1000 })).await;
    assert_eq!(count(&h.ingest(many(20, "domain", "x"), json!({})).await, 0..20, "accepted", None), 20);

    // Removed entirely.
    configure(&h, json!({})).await;
    assert_eq!(h.get("/settings/ingest").await["data"]["unlimited"], true);
    assert_eq!(count(&h.ingest(many(150, "network", "http.client"), json!({})).await, 0..150, "accepted", None), 150);

    // Sampling: rate 0 drops the kind, and only that kind; errors always stay.
    configure(&h, json!({ "sample_rates": { "network": 0.0 } })).await;
    let mut events = many(10, "network", "http.client");
    events.extend(many(5, "domain", "x"));
    events.push(error("error"));
    let res = h.ingest(events, json!({})).await;
    assert_eq!(count(&res, 0..10, "rejected", Some("sampled")), 10, "{res}");
    assert_eq!(res["results"][0]["detail"], "server-side sample rate for network is 0");
    assert_eq!(count(&res, 10..16, "accepted", None), 6);

    // Rate 0.5: each session is kept or dropped as a whole, the same way on a retry.
    configure(&h, json!({ "sample_rates": { "network": 0.5, "domain": 0.5 } })).await;
    let sessions: Vec<Uuid> = (0..40).map(|_| Uuid::new_v4()).collect();
    let events: Vec<Value> = sessions
        .iter()
        .flat_map(|s| {
            let of = |kind: &str, name: &str| event(kind, name, json!({ "session_id": s }));
            [of("network", "http.client"), of("domain", "offer.viewed"), of("network", "http.client"), error("error").tap(|e| e["session_id"] = json!(s))]
        })
        .collect();
    let res = h.ingest(events.clone(), json!({})).await;
    let first = outcomes(&res);
    let mut kept_sessions = 0;
    for chunk in first.chunks(4) {
        let telemetry = &chunk[..3];
        assert!(telemetry.iter().all(|o| o == &telemetry[0]), "a session must be kept or dropped as a whole: {chunk:?}");
        assert!(telemetry[0] == ("accepted".into(), None) || telemetry[0] == ("rejected".into(), Some("sampled".into())), "{chunk:?}");
        assert_eq!(chunk[3], ("accepted".into(), None), "the error of a sampled-out session is kept");
        kept_sessions += usize::from(telemetry[0].0 == "accepted");
    }
    assert!((5..=35).contains(&kept_sessions), "about half of 40 sessions should be kept, got {kept_sessions}");
    let retry = outcomes(&h.ingest(events, json!({})).await);
    for (a, b) in first.iter().zip(&retry) {
        match a.0.as_str() {
            "accepted" => assert_eq!(b.0, "duplicate"),
            _ => assert_eq!(a, b, "a sampled-out event stays sampled out"),
        }
    }

    let drops = h.get("/stats/ingest-drops?hours=1").await;
    let sampled = 10 + 2 * 3 * (40 - kept_sessions);
    assert_eq!(drops["data"]["by_reason"], json!({ "quota_exceeded": 20, "sampled": sampled }), "{drops}");
    assert_eq!(drops["data"]["total"], 20 + sampled);
    assert!(metrics(&h).await.contains(&format!("argus_ingest_dropped_events_total{{project=\"{}\",kind=\"network\",reason=\"sampled\"}}", h.a.project_id)));
}

trait Tap: Sized {
    fn tap(self, f: impl FnOnce(&mut Self)) -> Self;
}

impl Tap for Value {
    fn tap(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}
