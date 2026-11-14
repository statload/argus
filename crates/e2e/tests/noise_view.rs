//! The "Noise and budget" view (docs/adr/0041, docs/protocol/noise-view-v1.md) end to end: real
//! ingest, real worker, real Postgres. A seeded project — a noisy issue from two people, a rule
//! that fired often and was never acted on, one whose alerts were acted on, drops of every kind,
//! a sampled issue, an event budget near its limit, triage spend — is read back section by
//! section; every suggestion appears with its numbers, its action applied through the real route
//! changes the state and its undo restores it; canaries stay out; another tenant gets 404.
//!
//! Seeding notes: alerts are made by the real alert path and then dated back two days (an alert
//! is judged "ignored" only after the 24-hour acted-on window); three more regression alerts of
//! the noisy issue and 1 500 sampled events of the sampled issue are written directly, because
//! producing them for real would take days or thousands of events.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::triage::{Availability, PriceTable};
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use uuid::Uuid;

const RELEASE: &str = "shop@2.0.0";

fn error(code: &str, subject: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code, "subject_id": subject,
            "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } })
}

fn timeline(kind: &str, name: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": now_iso() })
}

fn defaults(environment: &str) -> Value {
    json!({ "release": RELEASE, "environment": environment, "platform": "web" })
}

fn config() -> ServerConfig {
    ServerConfig {
        triage: Availability { provider_configured: true, prices: PriceTable::default() },
        ingest_rate_per_sec: 1e6,
        ingest_burst: 1e6,
        ..Default::default()
    }
}

async fn call_as(h: &Harness, key: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = h.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), h.url(&format!("/api/v1/{path}"))).bearer_auth(key);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn ok(h: &Harness, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, res) = call_as(h, &h.a.admin_key, method, &format!("projects/app{path}"), body).await;
    assert!(status == 200 || status == 201, "{method} {path}: {status} {res}");
    res
}

/// Sends `{method, path, body}` as a suggestion's `action` / `undo` names it.
async fn apply(h: &Harness, call: &Value) -> Value {
    let method = call["method"].as_str().unwrap();
    let body = if call["body"].is_null() && method == "PUT" { Some(Value::Null) } else { (!call["body"].is_null()).then(|| call["body"].clone()) };
    let (status, res) = call_as(h, &h.a.admin_key, method, call["path"].as_str().unwrap(), body).await;
    assert_eq!(status, 200, "{call}: {res}");
    res
}

async fn send(h: &Harness, environment: &str, events: Vec<Value>) -> Value {
    let (status, body) = h.ingest_as(&h.a.ingest_key, events, defaults(environment)).await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn drain(h: &Harness) {
    while h.drain().await != Default::default() {}
}

async fn issue_of(h: &Harness, code: &str) -> String {
    let list = h.get(&format!("/issues?q={code}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {code}: {list}")).to_string()
}

async fn rule(h: &Harness, name: &str, environment: &str, url: &str) -> String {
    let res = ok(
        h,
        "POST",
        "/alert-rules",
        Some(json!({ "name": name, "trigger": "new_issue", "channel": "webhook", "webhook_url": url, "cooldown_secs": 60, "environment": environment })),
    )
    .await;
    res["data"]["id"].as_str().unwrap().to_string()
}

async fn exec(h: &Harness, sql: &str, binds: &[&str]) {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()));
    for b in binds {
        q = q.bind(Uuid::parse_str(b).unwrap());
    }
    q.execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn scalar(h: &Harness, sql: &str) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

async fn view(h: &Harness) -> Value {
    h.get("/noise").await
}

fn suggestion<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    v["data"]["suggestions"].as_array().unwrap().iter().find(|s| s["id"] == id)
}

fn rule_row<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["data"]["alerts"]["rules"].as_array().unwrap().iter().find(|r| r["rule_id"] == id).unwrap_or_else(|| panic!("rule {id} not in {v}"))
}

struct Seeded {
    noisy: String,
    sampled: String,
    canary_issue: String,
    loud: String,
    busy: String,
    watched: String,
    budget_max: i64,
}

async fn seed(h: &Harness) -> Seeded {
    let (url, _seen) = webhook_receiver(200).await;
    // "loud": production, never acted on. "busy": production too, edited before it fired (its
    // evidence starts there). "watched": staging, every alert acted on.
    let loud = rule(h, "loud", "production", &url).await;
    let busy = rule(h, "busy", "production", &url).await;
    ok(h, "PATCH", &format!("/alert-rules/{busy}"), Some(json!({ "name": "busy alerts" }))).await;
    let watched = rule(h, "watched", "staging", &url).await;
    ok(h, "PUT", "/settings/event-budget", Some(json!({ "period": "month", "max_events": 1_000_000 }))).await;

    // A noisy issue from two people, 22 quiet issues, a sampled one, some timeline, a canary.
    for _ in 0..3 {
        send(h, "production", (0..40).map(|i| error("NOISY", if i % 2 == 0 { "u1" } else { "u2" })).collect()).await;
    }
    send(h, "production", (0..22).map(|i| error(&format!("QUIET{i:02}"), &format!("q{i}"))).collect()).await;
    send(h, "production", vec![error("SAMPLED", "s0")]).await;
    let mut tl: Vec<Value> = (0..6).map(|i| timeline("navigation", &format!("/page/{i}"))).collect();
    tl.extend((0..4).map(|_| timeline("domain", "order.placed")));
    send(h, "production", tl).await;
    let (status, canary) = call_as(h, &h.a.admin_key, "POST", "projects/app/canaries", Some(json!({ "release": RELEASE, "platform": "web" }))).await;
    assert_eq!(status, 201, "{canary}");
    let token = canary["data"]["token"].as_str().unwrap();
    send(
        h,
        "production",
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
                     "exception": { "values": [{ "type": "Error", "message": format!("Argus verification error {token}") }] } })],
    )
    .await;
    send(h, "staging", vec![error("STAGE1", "t1"), error("STAGE2", "t2")]).await;
    drain(h).await;
    let noisy = issue_of(h, "NOISY").await;
    let sampled = issue_of(h, "SAMPLED").await;
    let canary_issue = {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM issues WHERE canary").fetch_one(&mut *tx).await.unwrap().to_string()
    };

    // Sampling: two of six kept whole, then the volume of a real storm (seeded).
    ok(h, "PUT", &format!("/issues/{sampled}/sampling"), Some(json!({ "keep_per_hour": 2 }))).await;
    send(h, "production", (1..=6).map(|i| error("SAMPLED", &format!("s{i}"))).collect()).await;
    drain(h).await;
    exec(h, "UPDATE issue_sampled_hours SET sampled = sampled + 1500 WHERE issue_id = $1", &[&sampled]).await;

    // "loud" alerted two days ago and nobody acted; three more regressions of the noisy issue.
    exec(h, "UPDATE alert_deliveries SET created_at = now() - interval '2 days' WHERE rule_id = $1", &[&loud]).await;
    for _ in 0..3 {
        exec(
            h,
            "INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload, state, created_at)
             SELECT gen_random_uuid(), r.tenant_id, r.project_id, r.id, $2, 'regression', 'seed:' || gen_random_uuid(), '{}', 'sent', now() - interval '3 days'
             FROM alert_rules r WHERE r.id = $1",
            &[&loud, &noisy],
        )
        .await;
    }
    // "watched": one issue acknowledged, a fix attempt reported for the other.
    let stage1 = issue_of(h, "STAGE1").await;
    let stage2 = issue_of(h, "STAGE2").await;
    ok(h, "PATCH", &format!("/issues/{stage1}"), Some(json!({ "state": "acknowledged" }))).await;
    ok(h, "POST", &format!("/issues/{stage2}/fix-attempts"), Some(json!({ "commit_sha": "0123456789abcdef0123456789abcdef01234567" }))).await;

    // What the SDK says it dropped.
    send(
        h,
        "production",
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "sdk.health", "occurred_at": now_iso(), "runtime_id": Uuid::now_v7(),
                     "attributes": { "queue_depth": 0, "dropped": { "sampled_out": 7, "overflow_low": 2 } } })],
    )
    .await;

    // Ingest: an error limit that drops errors, network sampled out.
    ok(
        h,
        "PUT",
        "/settings/ingest",
        Some(json!({ "max_errors_per_minute": 5, "sample_rates": { "network": 0.0 }, "event_budget": { "period": "month", "max_events": 1_000_000 } })),
    )
    .await;
    send(h, "production", (0..12).map(|i| error("LIMIT", &format!("l{i}"))).collect()).await;
    send(h, "production", (0..4).map(|i| timeline("network", &format!("GET /api/{i}"))).collect()).await;
    drain(h).await;

    // The budget at 85 % of what was stored: navigation is dropped from now on.
    let used = ok(h, "GET", "/settings/event-budget", None).await["data"]["usage"]["events"].as_i64().unwrap();
    let budget_max = (used as f64 / 0.85).ceil() as i64;
    ok(h, "PUT", "/settings/event-budget", Some(json!({ "period": "month", "max_events": budget_max }))).await;
    send(h, "production", (0..5).map(|i| timeline("navigation", &format!("/late/{i}"))).collect()).await;

    // Triage: on, Opus 5.5 with a 150 USD cap, 121 USD spent this month.
    ok(h, "PUT", "/settings/triage", Some(json!({ "enabled": true, "monthly_budget_usd_cents": 15000, "model": "claude-opus-5-5" }))).await;
    exec(
        h,
        "INSERT INTO triage_budget (tenant_id, project_id, month, spent_micro_usd, model_calls)
         SELECT tenant_id, id, date_trunc('month', now() AT TIME ZONE 'UTC')::date, 121000000, 40 FROM projects WHERE id = $1",
        &[&h.a.project_id.to_string()],
    )
    .await;
    drain(h).await;
    Seeded { noisy, sampled, canary_issue, loud, busy, watched, budget_max }
}

#[tokio::test]
async fn every_section_of_the_view_matches_the_seeded_project_and_canaries_stay_out() {
    let h = Harness::start_with(config()).await;
    let s = seed(&h).await;
    let v = view(&h).await;
    let d = &v["data"];
    assert_eq!((d["schema"].as_str(), d["window"]["days"].as_i64()), (Some("argus.noise_view"), Some(7)), "{v}");

    // Events: every stored event but the canary, by kind, app and release.
    let stored = scalar(&h, "SELECT count(*) FROM events e WHERE NOT EXISTS (SELECT 1 FROM canary_arrivals a WHERE a.event_id = e.event_id)").await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM canary_arrivals").await, 1);
    assert_eq!(d["events"]["total"].as_i64(), Some(stored), "{}", d["events"]);
    let kind = |k: &str| d["events"]["by_kind"].as_array().unwrap().iter().find(|x| x["kind"] == k).map_or(0, |x| x["events"].as_i64().unwrap());
    let stored_errors =
        scalar(&h, "SELECT count(*) FROM events e WHERE kind = 'error' AND NOT EXISTS (SELECT 1 FROM canary_arrivals a WHERE a.event_id = e.event_id)").await;
    assert_eq!(kind("error"), stored_errors);
    assert_eq!(kind("navigation"), 6, "the five late navigation events were dropped by the budget");
    assert_eq!(d["events"]["by_app"][0]["platform"], "web");
    assert_eq!(d["events"]["by_release"][0]["release"], RELEASE);
    assert_eq!(d["events"]["per_day"].as_array().unwrap().iter().map(|x| x["events"].as_i64().unwrap()).sum::<i64>(), stored);
    assert_eq!(d["events"]["limits"]["event_budget"]["max_events"].as_i64(), Some(s.budget_max));
    assert_eq!(d["events"]["limits"]["budget_usage"]["stage"], "shedding_low");
    assert_eq!(d["events"]["limits"]["max_errors_per_minute"], 5);

    // Dropped or sampled, and where.
    let dr = &d["dropped"];
    assert_eq!((dr["sdk"]["by_reason"]["sampled_out"].as_i64(), dr["sdk"]["by_reason"]["overflow_low"].as_i64()), (Some(7), Some(2)), "{dr}");
    assert_eq!(dr["sdk"]["total"], 9);
    let quota_dropped = scalar(&h, "SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops WHERE reason = 'quota_exceeded' AND kind = 'error'").await;
    assert!(quota_dropped >= 7, "at most five of the twelve LIMIT errors were kept");
    assert_eq!(dr["ingest"]["by_reason"]["quota_exceeded"].as_i64(), Some(quota_dropped));
    assert_eq!(dr["ingest"]["by_reason"]["sampled"], 4, "network sampled out");
    assert_eq!(dr["budget"]["total"], 5);
    assert_eq!(dr["budget"]["by_kind"][0]["kind"], "navigation");
    assert_eq!(dr["server_sampling"]["sampled_events"], 1504, "four real, 1 500 seeded");
    assert_eq!(dr["server_sampling"]["kept_events"], 2);
    assert_eq!(dr["server_sampling"]["issues"][0]["issue_id"], s.sampled.as_str());
    assert_eq!(dr["flood"]["events_held"], 0);
    assert_eq!(dr["total"].as_i64(), Some(9 + quota_dropped + 4 + 5 + dr["ingest"]["rejected"]["total"].as_i64().unwrap()));

    // Storage against its limits.
    assert_eq!(d["storage"]["artifacts"]["quota_bytes"].as_u64(), Some(argus_domain::artifact_quota::DEFAULT_QUOTA_BYTES));
    assert_eq!(d["storage"]["errors_stored"].as_i64(), Some(scalar(&h, "SELECT count(*) FROM error_events WHERE canary_id IS NULL").await));
    assert!(d["storage"]["database"]["bytes"].is_null() && d["storage"]["database"]["reason"].is_string());

    // Triage spend against the monthly budget.
    assert_eq!((d["triage"]["enabled"].as_bool(), d["triage"]["model"].as_str()), (Some(true), Some("claude-opus-5-5")));
    assert_eq!(d["triage"]["budget"]["spent_micro_usd"], 121_000_000);
    assert_eq!(d["triage"]["budget"]["cap_usd_cents"], 15000);

    // Alerts: loud ignored, watched acted on (one acknowledged, one fix attempt), busy pending.
    let loud = rule_row(&v, &s.loud);
    let loud_backdated = scalar(
        &h,
        "SELECT count(*) FROM alert_deliveries d JOIN alert_rules r ON r.id = d.rule_id WHERE r.name = 'loud' AND d.created_at < now() - interval '1 day'",
    )
    .await;
    assert_eq!(loud_backdated, 27, "NOISY, SAMPLED, 22 quiet issues, 3 seeded regressions");
    assert_eq!((loud["ignored"].as_i64(), loud["acted_on"].as_i64(), loud["acted_share"].as_f64()), (Some(27), Some(0), Some(0.0)), "{loud}");
    assert_eq!(loud["pending"], 1, "the LIMIT issue's alert is younger than 24 hours");
    let watched = rule_row(&v, &s.watched);
    assert_eq!((watched["alerts"].as_i64(), watched["acted_on"].as_i64(), watched["acted_share"].as_f64()), (Some(2), Some(2), Some(1.0)), "{watched}");
    assert_eq!((watched["acted_by"]["acknowledged"].as_i64(), watched["acted_by"]["fix_attempt"].as_i64()), (Some(1), Some(1)));
    let busy = rule_row(&v, &s.busy);
    assert_eq!((busy["alerts"].as_i64(), busy["pending"].as_i64(), busy["messages"].as_i64()), (Some(25), Some(25), Some(25)), "{busy}");
    assert!(busy["per_day"][0]["alerts"].as_i64().unwrap() == 25);
    assert_eq!(d["alerts"]["totals"]["alerts"].as_i64(), Some(28 + 25 + 2));
    assert_eq!(d["noisiest_rules"][0]["rule_id"], s.loud.as_str());

    // The noisiest issues: NOISY first, two people; no canary anywhere.
    let top = &d["noisiest_issues"][0];
    let errors = scalar(&h, "SELECT count(*) FROM issue_occurrences o JOIN issues i ON i.id = o.issue_id WHERE NOT i.canary").await;
    assert_eq!((top["issue_id"].as_str(), top["events"].as_i64(), top["people"].as_i64()), (Some(s.noisy.as_str()), Some(120), Some(2)), "{top}");
    assert_eq!(top["share"].as_f64(), Some((120.0 / errors as f64 * 1000.0).round() / 1000.0));
    assert_eq!(top["alerts"], 5, "loud: its new-issue alert and three regressions; busy: its new-issue alert");
    let text = v.to_string();
    assert!(!text.contains(&s.canary_issue), "the canary issue appears nowhere in the view");
    assert!(v["evidence_refs"].as_array().unwrap().iter().any(|r| r == &json!(format!("issue:{}", s.noisy))));
    assert_eq!(v["coverage"]["timeline_retention_days"], 14);

    // 30 days is the other window; anything else is refused.
    assert_eq!(h.get("/noise?days=30").await["data"]["window"]["days"], 30);
    let (status, _) = h.get_as(&h.a.read_key, "/api/v1/projects/app/noise?days=14").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn each_suggestion_carries_its_numbers_and_its_action_and_undo_work_through_the_real_routes() {
    let h = Harness::start_with_remote_mcp_config(config()).await;
    let s = seed(&h).await;
    let v = view(&h).await;
    let ids: Vec<&str> = v["data"]["suggestions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    let errors = scalar(&h, "SELECT count(*) FROM issue_occurrences o JOIN issues i ON i.id = o.issue_id WHERE NOT i.canary").await;

    // Sample the noisy issue.
    let sample = suggestion(&v, &format!("sample_noisy_issue:{}", s.noisy)).unwrap_or_else(|| panic!("{ids:?}"));
    let text = sample["text"].as_str().unwrap();
    assert!(text.contains(&format!("(120 of {errors})")) && text.contains("from 2 people"), "{text}");
    assert_eq!(sample["evidence"]["people"], 2);
    let mute = suggestion(&v, &format!("mute_ignored_issue:{}", s.noisy)).unwrap_or_else(|| panic!("{ids:?}")).clone();
    assert_eq!(mute["evidence"]["ignored_alerts"], 4, "loud's new-issue alert and three regressions; busy's is still pending");
    let applied = apply(&h, &sample["action"]).await;
    assert_eq!(applied["data"]["sampling"]["keep_per_hour"], 10);
    let after = view(&h).await;
    assert!(suggestion(&after, &format!("sample_noisy_issue:{}", s.noisy)).is_none(), "applied: gone");
    apply(&h, &sample["undo"]).await;
    assert!(h.get(&format!("/issues/{}/sampling", s.noisy)).await["data"]["sampling"].is_null(), "undo turned sampling off");
    let after = view(&h).await;
    assert!(suggestion(&after, &format!("sample_noisy_issue:{}", s.noisy)).is_none(), "undone: its evidence counts again from the change");
    assert!(suggestion(&after, &format!("mute_ignored_issue:{}", s.noisy)).is_none(), "the issue changed: its alert evidence restarts too");

    // Mute it (the action is still one valid call).
    let muted = apply(&h, &mute["action"]).await;
    assert_eq!(muted["data"]["mute"]["until_more_people"], 5);
    assert_eq!(h.get(&format!("/issues/{}/mute", s.noisy)).await["data"]["muted"], true);
    apply(&h, &mute["undo"]).await;
    assert_eq!(h.get(&format!("/issues/{}/mute", s.noisy)).await["data"]["muted"], false);

    // The sampled issue far over its sampling.
    let lower = suggestion(&v, &format!("lower_issue_sampling:{}", s.sampled)).unwrap_or_else(|| panic!("{ids:?}"));
    assert_eq!((lower["evidence"]["sampled"].as_i64(), lower["evidence"]["kept"].as_i64()), (Some(1504), Some(2)));
    assert_eq!(apply(&h, &lower["action"]).await["data"]["sampling"]["keep_per_hour"], 1);
    assert_eq!(apply(&h, &lower["undo"]).await["data"]["sampling"]["keep_per_hour"], 2);

    // Raise loud's minimum priority.
    let raise = suggestion(&v, &format!("raise_rule_min_priority:{}", s.loud)).unwrap_or_else(|| panic!("{ids:?}"));
    assert_eq!(raise["evidence"]["alerts"], 27);
    assert!(raise["text"].as_str().unwrap().contains("fired 27 times in the last 7 days and none was acted on"), "{raise}");
    assert_eq!(apply(&h, &raise["action"]).await["data"]["rule"]["min_priority"], "medium");
    assert!(suggestion(&view(&h).await, &format!("raise_rule_min_priority:{}", s.loud)).is_none(), "applied: gone");
    assert!(apply(&h, &raise["undo"]).await["data"]["rule"]["min_priority"].is_null());
    assert!(suggestion(&view(&h).await, &format!("raise_rule_min_priority:{}", s.loud)).is_none(), "undone: not back unchanged");
    assert!(suggestion(&v, &format!("raise_rule_min_priority:{}", s.watched)).is_none(), "its alerts were acted on");

    // busy as a digest.
    let digest = suggestion(&v, &format!("digest_busy_rule:{}", s.busy)).unwrap_or_else(|| panic!("{ids:?}"));
    assert_eq!(digest["evidence"]["messages"], 25);
    let put = apply(&h, &digest["action"]).await;
    assert_eq!(put["data"]["delivery"]["digest_minutes"], 60);
    apply(&h, &digest["undo"]).await;
    assert!(h.get(&format!("/alert-rules/{}/delivery", s.busy)).await["data"]["delivery"]["digest_minutes"].is_null());

    // The error limit (the one ingest-settings suggestion while it applies), then the budget.
    let quota = suggestion(&v, "raise_error_quota:project").unwrap_or_else(|| panic!("{ids:?}"));
    let lost = scalar(&h, "SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops WHERE reason = 'quota_exceeded' AND kind = 'error'").await;
    assert_eq!(quota["evidence"]["dropped_errors"].as_i64(), Some(lost));
    assert!(suggestion(&v, "raise_event_budget:project").is_none(), "one suggestion writes the ingest settings at a time");
    assert_eq!(apply(&h, &quota["action"]).await["data"]["settings"]["max_errors_per_minute"], 10);
    assert_eq!(apply(&h, &quota["undo"]).await["data"]["settings"]["max_errors_per_minute"], 5);
    let after = view(&h).await;
    assert!(suggestion(&after, "raise_error_quota:project").is_none(), "the limit was set again: nothing dropped since");
    let budget = suggestion(&after, "raise_event_budget:project").unwrap_or_else(|| panic!("{after}"));
    assert_eq!(budget["evidence"]["max_events"].as_i64(), Some(s.budget_max));
    assert!(budget["text"].as_str().unwrap().contains("85 % used"), "{budget}");
    let raised = apply(&h, &budget["action"]).await;
    assert!(raised["data"]["budget"]["max_events"].as_i64().unwrap() > s.budget_max);
    assert_eq!(apply(&h, &budget["undo"]).await["data"]["budget"]["max_events"].as_i64(), Some(s.budget_max));

    // The triage budget.
    let triage = suggestion(&v, "raise_triage_budget:project").unwrap_or_else(|| panic!("{ids:?}"));
    assert_eq!(triage["evidence"]["used_micro_usd"], 121_000_000);
    assert!(triage["text"].as_str().unwrap().contains("121.00 USD of its 150.00 USD"), "{triage}");
    let new_cents = triage["action"]["body"]["monthly_budget_usd_cents"].as_i64().unwrap();
    assert_eq!(apply(&h, &triage["action"]).await["data"]["settings"]["monthly_budget_usd_cents"].as_i64(), Some(new_cents));
    assert_eq!(apply(&h, &triage["undo"]).await["data"]["settings"]["monthly_budget_usd_cents"], 15000);

    // Every suggestion says it can be undone and names its thresholds.
    for sg in v["data"]["suggestions"].as_array().unwrap() {
        assert!(sg["reversible"].as_str().unwrap().starts_with("Undo"), "{sg}");
        assert!(sg["threshold"].as_object().is_some_and(|t| !t.is_empty()), "{sg}");
    }

    // The MCP tool returns the same view with the suggestions, read-only.
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "get_noise_budget", "arguments": { "project": "app" } } });
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(&h.a.read_key)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&body)
        .send()
        .await
        .unwrap();
    let text = res.text().await.unwrap();
    let json_text = text.lines().find_map(|l| l.strip_prefix("data:")).map(str::trim).unwrap_or(&text);
    let reply: Value = serde_json::from_str(json_text).unwrap();
    let tool: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(tool["data"]["schema"], "argus.noise_view", "{tool}");
    assert!(!tool["data"]["suggestions"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_dismissed_suggestion_stays_away_until_undone_and_other_tenants_and_readers_cannot_touch_it() {
    let h = Harness::start_with(config()).await;
    let s = seed(&h).await;
    let id = format!("digest_busy_rule:{}", s.busy);
    let v = view(&h).await;
    let dismiss = suggestion(&v, &id).unwrap()["dismiss"].clone();

    // A read key may read the suggestions, not dismiss them.
    let (status, _) = call_as(&h, &h.a.read_key, "POST", dismiss["path"].as_str().unwrap(), None).await;
    assert_eq!(status, 403);
    assert_eq!(v["data"]["can_apply"], false);

    let (status, res) = call_as(&h, &h.a.admin_key, "POST", dismiss["path"].as_str().unwrap(), None).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!((res["data"]["dismissed"].as_bool(), res["data"]["undo"]["method"].as_str()), (Some(true), Some("DELETE")));
    let after = view(&h).await;
    assert!(suggestion(&after, &id).is_none(), "dismissed: gone");
    assert_eq!(after["data"]["dismissed"][0]["id"], id.as_str());
    assert_eq!(scalar(&h, "SELECT count(*) FROM audit_log WHERE action = 'noise.suggestion.dismiss'").await, 1);
    // Only a suggestion the view makes now can be dismissed.
    let (status, _) = call_as(&h, &h.a.admin_key, "POST", &format!("projects/app/noise/suggestions/digest_busy_rule:{}/dismiss", Uuid::now_v7()), None).await;
    assert_eq!(status, 404);

    // Undo brings it back with the same evidence.
    apply(&h, &res["data"]["undo"]).await;
    let back = view(&h).await;
    assert_eq!(suggestion(&back, &id).unwrap()["evidence"], suggestion(&v, &id).unwrap()["evidence"]);

    // Another tenant: the project does not exist for it.
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let (status, _) = h.get_as(&b.read_key, &format!("/api/v1/projects/{}/noise", h.a.project_id)).await;
    assert_eq!(status, 404);
    let (status, _) = call_as(&h, &b.admin_key, "POST", &format!("projects/{}/noise/suggestions/{id}/dismiss", h.a.project_id), None).await;
    assert_eq!(status, 404);
    // And its own view is empty of A's data.
    let (status, own) = h.get_as(&b.read_key, "/api/v1/projects/other/noise").await;
    assert_eq!(status, 200);
    assert_eq!(own["data"]["events"]["total"], 0);
    assert!(own["data"]["suggestions"].as_array().unwrap().is_empty());
}
