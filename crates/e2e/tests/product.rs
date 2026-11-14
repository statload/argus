//! Product-level guarantees from the RFC test matrix: isolation, limits, PII, deletion,
//! issue lifecycle, timeline / trace / investigation bundle, dashboard auth.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_storage_postgres::sqlx::{self, Row};
use serde_json::{Value, json};
use std::io::Write;
use uuid::Uuid;

fn domain(name: &str, extra: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": name, "occurred_at": now_iso() });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn stackless_error(release: &str, occurred_at: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": occurred_at, "release": release, "platform": "node",
            "error_code": "OFFER_LIMIT", "attributes": { "route": "offer.submit" },
            "exception": { "handled": true, "mechanism": "trpc", "values": [{ "type": "TRPCError", "message": "limit reached" }] } })
}

#[tokio::test]
async fn tenant_isolation_holds_at_api_and_database_level() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await; // same slug on purpose

    let ev = stackless_error("web@1", &now_iso());
    let event_id = ev["event_id"].as_str().unwrap().to_string();
    h.ingest(
        vec![ev, domain("a.only", json!({"session_id": "0193b2c4-0000-7000-8000-0000000000a1", "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736"}))],
        json!({}),
    )
    .await;
    h.drain().await;
    let issue_id = h.event(&event_id).await["issue_id"].as_str().unwrap().to_string();

    // Tenant B's credentials see nothing of A — and get the same answer as for a random id.
    let random = Uuid::now_v7();
    for path in [
        format!("/api/v1/projects/app/events/{event_id}"),
        format!("/api/v1/projects/app/issues/{issue_id}"),
        format!("/api/v1/projects/app/issues/{issue_id}/bundle"),
        "/api/v1/projects/app/sessions/0193b2c4-0000-7000-8000-0000000000a1/timeline".to_string(),
        "/api/v1/projects/app/traces/4bf92f3577b34da6a3ce929d0e0e4736".to_string(),
        format!("/api/v1/projects/{}/events/{event_id}", h.a.project_id), // A's project id with B's key
    ] {
        let (status, body) = h.get_as(&b.read_key, &path).await;
        assert_eq!(status, 404, "{path} leaked: {body}");
    }
    let (s1, b1) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/events/{event_id}")).await;
    let (s2, b2) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/events/{random}")).await;
    assert_eq!((s1, &b1), (s2, &b2), "existing-but-foreign and non-existent must be indistinguishable");
    let (_, list) = h.get_as(&b.read_key, "/api/v1/projects/app/issues").await;
    assert_eq!(list["data"].as_array().unwrap().len(), 0);

    // Artifact sets are per tenant: B cannot read A's, and may reuse the same id independently.
    let manifest = json!({ "schema_version": 1, "artifact_set_id": "shared-id", "platform": "web",
        "files": [{ "kind": "js_bundle", "name": "a.js", "sha256": "a".repeat(64), "size": 3 }] });
    assert_eq!(h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&manifest).send().await.unwrap().status(), 201);
    assert_eq!(h.http.get(h.url("/v1/artifact-sets/shared-id")).bearer_auth(&b.upload_key).send().await.unwrap().status(), 404);
    assert_eq!(h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&b.upload_key).json(&manifest).send().await.unwrap().status(), 201);

    // Database level: the runtime role bound to tenant B (or to nothing) sees zero of A's rows,
    // even with no WHERE clause at all.
    for tenant in [Some(b.tenant_id), None] {
        let mut tx = match tenant {
            Some(t) => h.db.tenant_tx(t).await.unwrap(),
            None => h.db.pool().begin().await.unwrap(),
        };
        for table in ["events", "error_events", "issues", "issue_occurrences", "sessions", "event_dedup", "projects", "api_keys"] {
            let n: i64 = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table} WHERE tenant_id = '{}'", h.a.tenant_id)))
                .fetch_one(&mut *tx)
                .await
                .unwrap()
                .get(0);
            assert_eq!(n, 0, "{table} visible across tenants (bound to {tenant:?})");
        }
        // Writing a row for another tenant is refused by the policy's WITH CHECK.
        let insert = sqlx::query("INSERT INTO releases (tenant_id, project_id, release, first_seen_at, last_seen_at) VALUES ($1, $2, 'x', now(), now())")
            .bind(h.a.tenant_id)
            .bind(h.a.project_id)
            .execute(&mut *tx)
            .await;
        assert!(insert.is_err(), "cross-tenant insert must fail");
    }
    let role: (bool, bool) = sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
        .fetch_one(h.db.pool())
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!(role, (false, false), "tests must run as a role that RLS binds");
}

#[tokio::test]
async fn credentials_and_key_kinds_are_enforced() {
    let h = Harness::start().await;
    let ev = || vec![domain("x", json!({}))];
    assert_eq!(h.http.post(h.url("/v1/events")).json(&json!({"schema_version":1,"events":ev()})).send().await.unwrap().status(), 401);
    assert_eq!(h.ingest_as("argus_pk_doesnotexist", ev(), json!({})).await.0, 401);
    // Wrong kinds: a read key cannot ingest, the public ingest key cannot read or upload.
    assert_eq!(h.ingest_as(&h.a.read_key, ev(), json!({})).await.0, 403);
    assert_eq!(h.get_as(&h.a.ingest_key, "/api/v1/projects/app/issues").await.0, 403);
    assert_eq!(h.http.get(h.url("/v1/artifact-sets/x")).bearer_auth(&h.a.ingest_key).send().await.unwrap().status(), 403);
    // Read key cannot mutate.
    let res = h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.read_key).json(&json!({"subject_id": "u"})).send().await.unwrap();
    assert_eq!(res.status(), 403);
    // Beacon style: key in the query string, text/plain body.
    let batch = json!({"schema_version":1,"events":ev()}).to_string();
    let res = h.http.post(h.url(&format!("/v1/events?key={}", h.a.ingest_key))).header("content-type", "text/plain").body(batch).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");
    // Revocation takes effect (cache TTL is bypassed by using a key never seen before).
    let fresh = h.db.create_api_key(h.a.tenant_id, Some(h.a.project_id), argus_storage_postgres::auth::KeyKind::Ingest, "tmp").await.unwrap();
    assert_eq!(h.db.revoke_api_key(h.a.tenant_id, &fresh[..17]).await.unwrap(), 1);
    assert_eq!(h.ingest_as(&fresh, ev(), json!({})).await.0, 401);
}

#[tokio::test]
async fn hostile_and_malformed_input_is_bounded_per_event() {
    let h = Harness::start().await;
    let good = domain("ok.event", json!({"attributes": {"password": "hunter2", "note": "mail a@b.co", "url": "https://api.example.com/users/42?token=abc"}}));
    let good_id = good["event_id"].clone();
    let body = h
        .ingest(
            vec![
                good,
                json!({"event_id": "not-a-uuid", "kind": "domain", "name": "x", "occurred_at": now_iso()}),
                json!({"event_id": Uuid::now_v7(), "kind": "video", "occurred_at": now_iso()}),
                json!({"event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso()}),
                json!({"event_id": Uuid::now_v7(), "kind": "domain", "name": "big", "occurred_at": now_iso(), "attributes": {"blob": "x".repeat(40_000)}}),
                json!({"event_id": Uuid::now_v7(), "kind": "domain", "name": "old", "occurred_at": "2020-01-01T00:00:00Z"}),
                json!({"event_id": good_id, "kind": "domain", "name": "dup", "occurred_at": now_iso()}),
            ],
            json!({}),
        )
        .await;
    let r = body["results"].as_array().unwrap();
    let pairs: Vec<(&str, &str)> = r.iter().map(|x| (x["status"].as_str().unwrap(), x["reason"].as_str().unwrap_or(""))).collect();
    assert_eq!(
        pairs,
        [
            ("accepted", ""),
            ("rejected", "invalid_schema"),
            ("rejected", "unsupported_kind"),
            ("rejected", "invalid_schema"),
            ("rejected", "too_large"),
            ("rejected", "too_old"),
            ("rejected", "duplicate_in_batch")
        ]
    );
    assert_eq!(r[1]["index"], 1);
    assert!(r[1]["event_id"].is_null());

    // PII never reaches the database.
    let stored: Value = {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("SELECT payload FROM events").fetch_one(&mut *tx).await.unwrap().get(0)
    };
    assert_eq!(stored["attributes"]["password"], "[redacted]");
    assert_eq!(stored["attributes"]["note"], "mail [email]");
    assert_eq!(stored["attributes"]["url"], "https://api.example.com/users/:id");
    assert!(!stored.to_string().contains("hunter2") && !stored.to_string().contains("a@b.co") && !stored.to_string().contains("token=abc"));

    let post = |body: Vec<u8>, gzip: bool| {
        let mut req = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).header("content-type", "application/json");
        if gzip {
            req = req.header("content-encoding", "gzip");
        }
        req.body(body).send()
    };
    // Envelope-level failures are terminal 4xx, never 5xx.
    assert_eq!(post(b"{not json".to_vec(), false).await.unwrap().status(), 400);
    assert_eq!(post(json!({"schema_version": 2, "events": [{}]}).to_string().into_bytes(), false).await.unwrap().status(), 400);
    assert_eq!(post(json!({"schema_version": 1, "events": []}).to_string().into_bytes(), false).await.unwrap().status(), 400);
    let deep = format!("{{\"schema_version\":1,\"events\":[{}1{}]}}", "[".repeat(5000), "]".repeat(5000));
    assert_eq!(post(deep.into_bytes(), false).await.unwrap().status(), 400);
    let many: Vec<Value> = (0..201).map(|_| domain("x", json!({}))).collect();
    assert_eq!(post(json!({"schema_version": 1, "events": many}).to_string().into_bytes(), false).await.unwrap().status(), 413);
    // Wire size cap (1 MiB) and decompression bomb (tiny gzip → > 5 MiB).
    assert_eq!(post(vec![b' '; 1024 * 1024 + 1], false).await.unwrap().status(), 413);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&vec![b' '; 6 * 1024 * 1024]).unwrap();
    let bomb = gz.finish().unwrap();
    assert!(bomb.len() < 64 * 1024);
    assert_eq!(post(bomb, true).await.unwrap().status(), 413);
    assert_eq!(h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).header("content-encoding", "br").body("x").send().await.unwrap().status(), 415);
    // A valid gzip batch is accepted.
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(json!({"schema_version": 1, "events": [domain("gz", json!({}))]}).to_string().as_bytes()).unwrap();
    assert_eq!(post(gz.finish().unwrap(), true).await.unwrap().status(), 200);

    // The server is still healthy and stored exactly the two valid events.
    assert_eq!(h.http.get(h.url("/ready")).send().await.unwrap().status(), 200);
    assert_eq!(h.count("SELECT count(*) FROM events").await, 2);
}

#[tokio::test]
async fn rate_limit_answers_429_with_retry_after() {
    let h = Harness::start_with(argus_server::ServerConfig { ingest_rate_per_sec: 1.0, ingest_burst: 5.0, ..Default::default() }).await;
    let batch = || (0..3).map(|_| domain("x", json!({}))).collect::<Vec<_>>();
    assert_eq!(h.ingest_as(&h.a.ingest_key, batch(), json!({})).await.0, 200);
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&json!({"schema_version":1,"events":batch()})).send().await.unwrap();
    assert_eq!(res.status(), 429);
    assert!(res.headers()["retry-after"].to_str().unwrap().parse::<u64>().unwrap() >= 1);
    assert_eq!(h.count("SELECT count(*) FROM events").await, 3, "a throttled batch must not be partially stored");
}

#[tokio::test]
async fn artifact_sets_are_immutable_and_idempotent() {
    let h = Harness::start().await;
    let manifest = |sha: &str| {
        json!({ "schema_version": 1, "artifact_set_id": "web-1", "platform": "web",
        "files": [{ "kind": "js_bundle", "name": "a.js", "sha256": sha, "size": 3 }] })
    };
    let post = |m: Value| h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send();
    assert_eq!(post(manifest(&"a".repeat(64))).await.unwrap().status(), 201);
    assert_eq!(post(manifest(&"a".repeat(64))).await.unwrap().status(), 200);
    let conflict = post(manifest(&"b".repeat(64))).await.unwrap();
    assert_eq!(conflict.status(), 409);
    assert_eq!(conflict.json::<Value>().await.unwrap()["error"]["code"], "manifest_conflict");
    // Body that does not hash to the promised value is refused; traversal-shaped names never register.
    let sha = argus_e2e::sha256(b"abc");
    assert_eq!(post(json!({ "schema_version": 1, "artifact_set_id": "web-2", "platform": "web", "files": [{ "kind": "js_bundle", "name": "a.js", "sha256": sha, "size": 3 }] })).await.unwrap().status(), 201);
    let put = h.http.put(h.url(&format!("/v1/artifact-sets/web-2/files/{sha}"))).bearer_auth(&h.a.upload_key).body("abd").send().await.unwrap();
    assert_eq!(put.status(), 422);
    assert_eq!(put.json::<Value>().await.unwrap()["error"]["code"], "hash_mismatch");
    let bad = post(json!({ "schema_version": 1, "artifact_set_id": "web-3", "platform": "web", "files": [{ "kind": "js_bundle", "name": "../../etc/passwd", "sha256": sha, "size": 3 }] })).await.unwrap();
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn subject_deletion_removes_data_and_blocks_late_uploads() {
    let h = Harness::start().await;
    let session = "0193b2c4-0000-7000-8000-0000000000d1";
    let err = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "subject_id": "user-42",
                      "exception": { "values": [{ "type": "Error", "message": "boom" }] } });
    let other = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "subject_id": "user-7",
                        "exception": { "values": [{ "type": "Error", "message": "boom" }] } });
    // An event of the same session without a subject id is still that person's activity.
    h.ingest(vec![err, domain("screen.view", json!({"session_id": session})), other], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT occurrence_count FROM issues").await, 2);

    let res =
        h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.admin_key).json(&json!({"subject_id": "user-42"})).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;

    assert_eq!(h.count("SELECT count(*) FROM events").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM error_events").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM sessions").await, 0);
    assert_eq!(h.count("SELECT occurrence_count FROM issues").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM deletion_requests WHERE state = 'completed'").await, 1);
    let leftovers: i64 = {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query(
            "SELECT (SELECT count(*) FROM events WHERE payload::text LIKE '%user-42%') + (SELECT count(*) FROM audit_log WHERE detail::text LIKE '%user-42%')",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .get(0)
    };
    assert_eq!(leftovers, 0, "the subject must not survive in payloads or the audit trail");

    // A phone that was offline uploads the deleted user's old events afterwards.
    let late = h.ingest(vec![domain("late.offline", json!({"subject_id": "user-42"})), domain("fine", json!({"subject_id": "user-7"}))], json!({})).await;
    assert_eq!((late["results"][0]["status"].as_str(), late["results"][0]["reason"].as_str()), (Some("rejected"), Some("subject_deleted")));
    assert_eq!(late["results"][1]["status"], "accepted");
}

#[tokio::test]
async fn regression_requires_a_release_that_is_not_older_than_the_fix() {
    let h = Harness::start().await;
    let t = |mins: i64| (chrono::Utc::now() - chrono::Duration::minutes(mins)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    h.ingest(vec![stackless_error("app@1.0.0", &t(60))], json!({})).await;
    h.drain().await;
    let issue = h.get("/issues").await["data"][0].clone();
    let id = issue["id"].as_str().unwrap();
    assert_eq!(issue["state"], "new");

    // The fix ships in 1.1.0 (the release must be known to the server to be orderable).
    h.ingest(vec![domain("app.start", json!({"release": "app@1.1.0"}))], json!({})).await;
    h.drain().await;
    let patch = |key: &str, body: Value| h.http.patch(h.url(&format!("/api/v1/projects/app/issues/{id}"))).bearer_auth(key).json(&body).send();
    assert_eq!(patch(&h.a.read_key, json!({"state": "resolved"})).await.unwrap().status(), 403);
    assert_eq!(patch(&h.a.admin_key, json!({"state": "regressed"})).await.unwrap().status(), 400);
    assert_eq!(patch(&h.a.admin_key, json!({"state": "resolved", "resolved_in_release": "app@1.1.0"})).await.unwrap().status(), 200);
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'issue.state'").await, 1);

    // An old offline build uploads the same error later: counted, but NOT a regression.
    h.ingest(vec![stackless_error("app@1.0.0", &now_iso())], json!({})).await;
    h.drain().await;
    let issue = h.get(&format!("/issues/{id}")).await["data"].clone();
    assert_eq!((issue["state"].as_str(), issue["occurrence_count"].as_i64()), (Some("resolved"), Some(2)));

    // The fixed release shows it again: regression.
    h.ingest(vec![stackless_error("app@1.1.0", &now_iso())], json!({})).await;
    h.drain().await;
    let issue = h.get(&format!("/issues/{id}")).await["data"].clone();
    assert_eq!((issue["state"].as_str(), issue["occurrence_count"].as_i64()), (Some("regressed"), Some(3)));

    let cmp = h.get("/releases/compare?base=app@1.0.0&target=app@1.1.0").await;
    assert_eq!(cmp["data"]["issues"][0]["classification"], "regressed");
    assert_eq!((cmp["data"]["issues"][0]["base_count"].as_i64(), cmp["data"]["issues"][0]["target_count"].as_i64()), (Some(2), Some(1)));
    // Different error codes on the same route are different issues.
    let mut other = stackless_error("app@1.1.0", &now_iso());
    other["error_code"] = json!("FORBIDDEN");
    h.ingest(vec![other], json!({})).await;
    h.drain().await;
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 2);
    assert_eq!(h.get("/issues?state=regressed").await["data"].as_array().unwrap().len(), 1);
}

/// The RFC's headline question: a failed "submit offer" seen from the phone, the backend and
/// the agent's evidence bundle, linked by session, trace and operation.
#[tokio::test]
async fn failed_operation_is_correlated_across_client_server_and_bundle() {
    let h = Harness::start().await;
    let (session, op, trace) = ("0193b2c4-0000-7000-8000-0000000000e1", "0193b2c4-0000-7000-8000-0000000000e2", "4bf92f3577b34da6a3ce929d0e0e4736");
    let (client_span, server_span, proc_span) = ("00f067aa0ba902b7", "1111111111111111", "2222222222222222");
    let t = |ms: i64| (chrono::Utc::now() - chrono::Duration::milliseconds(10_000 - ms)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mobile = json!({ "session_id": session, "runtime_id": "0193b2c4-0000-7000-8000-0000000000e3", "platform": "ios", "release": "app@1.2.0+34", "subject_id": "user-9" });
    let ev = |kind: &str, name: &str, at: i64, seq: i64, extra: Value| {
        let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": t(at), "sequence": seq });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let failed = ev(
        "domain",
        "offer.submit.failed",
        900,
        5,
        json!({"operation_id": op, "outcome": "error", "error_code": "OFFER_LIMIT", "duration_ms": 420, "trace_id": trace}),
    );
    h.ingest(
        vec![
            ev("session", "session.start", 0, 0, json!({})),
            ev("navigation", "navigation", 100, 1, json!({"attributes": {"from": "Home", "to": "ListingDetail"}})),
            ev("domain", "offer.submit.started", 480, 2, json!({"operation_id": op})),
            ev(
                "network",
                "http.client",
                500,
                3,
                json!({"trace_id": trace, "span_id": client_span, "duration_ms": 390, "outcome": "error", "operation_id": op,
                "attributes": {"method": "POST", "host": "api.example.com", "route": "/api/trpc/offer.submit", "status_code": 500}}),
            ),
            failed,
            ev("health", "sdk.health", 950, 9, json!({"attributes": {"queue_depth": 3, "dropped": {"queue_full": 4}}})),
        ],
        mobile,
    )
    .await;
    // Backend, separate SDK + batch, same trace and operation.
    let server_error = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": t(700), "trace_id": trace, "span_id": proc_span, "operation_id": op,
        "error_code": "OFFER_LIMIT", "attributes": {"procedure": "offer.submit"},
        "exception": { "handled": true, "mechanism": "trpc", "values": [{ "type": "TRPCError", "message": "Offer limit reached for listing 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f" }] } });
    let server_error_id = server_error["event_id"].as_str().unwrap().to_string();
    h.ingest(
        vec![
            json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/trpc", "occurred_at": t(520), "trace_id": trace, "span_id": server_span, "parent_span_id": client_span, "duration_ms": 300, "span": {"kind": "server", "status": "error"} }),
            json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "trpc.offer.submit", "occurred_at": t(530), "trace_id": trace, "span_id": proc_span, "parent_span_id": server_span, "duration_ms": 250, "operation_id": op, "span": {"kind": "internal", "status": "error"} }),
            // A job span whose parent hop was never delivered.
            json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "bullmq.notify", "occurred_at": t(800), "trace_id": trace, "span_id": "3333333333333333", "parent_span_id": "9999999999999999", "duration_ms": 10, "span": {"kind": "consumer"} }),
            server_error,
        ],
        json!({ "platform": "node", "release": "api@2026.11.12", "environment": "production" }),
    )
    .await;
    h.drain().await;

    // Timeline: ordered, with honest coverage (SDK said it dropped 4 events; sequences have gaps).
    let tl = h.get(&format!("/sessions/{session}/timeline")).await;
    let names: Vec<&str> = tl["data"]["events"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["session.start", "navigation", "offer.submit.started", "http.client", "offer.submit.failed", "sdk.health"]);
    assert_eq!(tl["coverage"]["sdk_reported_dropped"], 4);
    assert!(tl["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("dropping 4 events")));
    // Pagination is stable and complete.
    let p1 = h.get(&format!("/sessions/{session}/timeline?limit=4")).await;
    assert_eq!((p1["data"]["events"].as_array().unwrap().len(), p1["truncated"].as_bool()), (4, Some(true)));
    let p2 = h.get(&format!("/sessions/{session}/timeline?limit=4&cursor={}", p1["next_cursor"].as_str().unwrap().replace('+', "%2B"))).await;
    assert_eq!((p2["data"]["events"].as_array().unwrap().len(), p2["truncated"].as_bool()), (2, Some(false)));

    // Trace: client span → server span → procedure span (with the error attached); orphan flagged.
    let tr = h.get(&format!("/traces/{trace}")).await;
    let root = &tr["data"]["spans"][0];
    assert_eq!((root["name"].as_str(), root["platform"].as_str()), (Some("http.client"), Some("ios")));
    let procedure = &root["children"][0]["children"][0];
    assert_eq!(procedure["name"], "trpc.offer.submit");
    assert_eq!(procedure["events"][0]["event_id"], server_error_id.as_str());
    assert_eq!(tr["coverage"]["missing_parents"], 1);
    assert!(tr["data"]["spans"].as_array().unwrap().iter().any(|s| s["missing_parent"] == true && s["name"] == "bullmq.notify"));

    // Operation view joins both sides without needing the trace.
    let opv = h.get(&format!("/operations/{op}")).await;
    let mut platforms: Vec<&str> = opv["coverage"]["platforms"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    platforms.sort();
    assert_eq!(platforms, ["ios", "node"]);

    // Bundle for the server-side issue: evidence + explicit uncertainties, within the byte budget.
    let issue_id = h.event(&server_error_id).await["issue_id"].as_str().unwrap().to_string();
    let bundle = h.get(&format!("/issues/{issue_id}/bundle")).await;
    let refs: Vec<&str> = bundle["evidence_refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
    assert!(
        refs.contains(&format!("event:{server_error_id}").as_str())
            && refs.contains(&format!("trace:{trace}").as_str())
            && refs.contains(&format!("issue:{issue_id}").as_str())
    );
    assert_eq!(bundle["data"]["trace"]["coverage"]["missing_parents"], 1);
    assert!(bundle["data"]["operation_events"].as_array().unwrap().iter().any(|e| e["name"] == "offer.submit.failed"));
    let unc = bundle["data"]["uncertainties"].to_string();
    assert!(unc.contains("no session_id") && unc.contains("artifact_set_id"), "uncertainties: {unc}");
    assert!(bundle["warnings"].to_string().contains("untrusted"));
    let small = h.get(&format!("/issues/{issue_id}/bundle?max_bytes=4096")).await;
    assert_eq!(small["truncated"], true);
    assert!(serde_json::to_vec(&small["data"]).unwrap().len() <= 4096, "bundle exceeds its byte budget");

    // SDK health surfaces the drops; session summary is exact.
    let health = h.get("/health/sdk").await;
    assert_eq!(health["data"]["sdk"]["drops_by_reason"]["queue_full"], 4);
    assert_eq!(h.count("SELECT event_count FROM sessions").await, 6);
    assert_eq!(h.get("/stats/errors?hours=2").await["data"].as_array().unwrap().iter().map(|b| b["count"].as_i64().unwrap()).sum::<i64>(), 1);
}

fn page_view(route: &str, attrs: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "web_vitals", "occurred_at": now_iso(), "platform": "web",
                        "attributes": { "route": route, "navigation_type": "navigate", "reported_on": "hidden" } });
    for (k, v) in attrs.as_object().unwrap() {
        e["attributes"][k] = v.clone();
    }
    e
}

#[tokio::test]
async fn web_vitals_p75_per_route_is_queryable_and_tenant_scoped() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await; // same slug on purpose
    let vital = |v: f64| json!({ "value": v, "rating": "good" });
    // /offers/:id — four page loads; LCP 1000..4000 → p75 (continuous) = 3250.
    let mut events: Vec<Value> = [1000.0, 2000.0, 3000.0, 4000.0]
        .iter()
        .map(|lcp| page_view("/offers/:id", json!({ "lcp": vital(*lcp), "ttfb": vital(100.0), "cls": vital(0.05), "inp": vital(600.0) })))
        .collect();
    // Soft navigation on the same route: CLS only (no LCP / TTFB sample).
    let mut soft = page_view("/offers/:id", json!({ "cls": vital(0.45) }));
    soft["attributes"]["navigation_type"] = json!("soft");
    events.push(soft);
    // /home — one clean view plus hostile shapes that must be ignored, not break the aggregate.
    events.push(page_view("/home", json!({ "lcp": vital(1200.0), "fcp": vital(700.0) })));
    events.push(page_view("/home", json!({ "lcp": { "value": "fast" }, "fcp": { "value": -5 }, "ttfb": { "value": 1e300 }, "cls": "n/a" })));
    // The SDK never sends an id, but the server scrubs path-like attributes again anyway.
    events.push(page_view("/users/1234567/settings?tab=security", json!({ "ttfb": vital(2000.0) })));
    // Other navigation events are not page-view reports.
    events.push(json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "navigation", "occurred_at": now_iso(),
                        "attributes": { "to": "/offers/:id", "lcp": { "value": 99999 } } }));
    let ack = h.ingest(events, json!({})).await;
    assert!(ack["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{ack}");
    // Tenant B has its own, much worse numbers on the same route.
    let (status, _) = h.ingest_as(&b.ingest_key, vec![page_view("/offers/:id", json!({ "lcp": vital(90000.0) }))], json!({})).await;
    assert_eq!(status, 200);
    h.drain().await;

    let res = h.get("/stats/web-vitals?hours=2").await;
    assert_eq!(res["schema_version"], 1);
    assert_eq!(res["truncated"], false);
    assert_eq!(res["coverage"]["percentile"], 75);
    let rows = res["data"].as_array().unwrap();
    assert_eq!(rows.iter().map(|r| r["route"].as_str().unwrap()).collect::<Vec<_>>(), ["/offers/:id", "/home", "/users/:id/settings"]);

    let offers = &rows[0];
    assert_eq!(offers["page_views"], 5);
    assert_eq!(offers["metrics"]["lcp"], json!({ "p75": 3250, "samples": 4, "rating": "needs-improvement" }));
    assert_eq!(offers["metrics"]["ttfb"], json!({ "p75": 100, "samples": 4, "rating": "good" }));
    assert_eq!(offers["metrics"]["inp"], json!({ "p75": 600, "samples": 4, "rating": "poor" }));
    // CLS: 0.05 ×4 and 0.45 → p75 = 0.05 (the soft view is the 5th sample, above the 75th percentile).
    assert_eq!(offers["metrics"]["cls"]["samples"], 5);
    assert!((offers["metrics"]["cls"]["p75"].as_f64().unwrap() - 0.05).abs() < 1e-9);
    assert_eq!(offers["metrics"]["cls"]["rating"], "good");
    assert!(offers["metrics"].get("fcp").is_none());

    let home = &rows[1];
    assert_eq!(home["page_views"], 2);
    assert_eq!(home["metrics"], json!({ "lcp": { "p75": 1200, "samples": 1, "rating": "good" }, "fcp": { "p75": 700, "samples": 1, "rating": "good" } }));
    assert_eq!(rows[2]["metrics"]["ttfb"]["rating"], "poor");

    // Route cap: the busiest routes stay, the envelope says the list is cut.
    let top = h.get("/stats/web-vitals?hours=2&limit=1").await;
    assert_eq!(top["data"].as_array().unwrap().len(), 1);
    assert_eq!(top["data"][0]["route"], "/offers/:id");
    assert_eq!(top["truncated"], true);

    // A window that ends before the events were received is empty, not an error.
    let past = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(h.get(&format!("/stats/web-vitals?to={past}&hours=1")).await["data"], json!([]));

    // Tenant isolation and key kinds: B sees only its own row; an ingest key cannot read.
    let (status, theirs) = h.get_as(&b.read_key, "/api/v1/projects/app/stats/web-vitals").await;
    assert_eq!(status, 200);
    assert_eq!(theirs["data"].as_array().unwrap().len(), 1);
    assert_eq!(theirs["data"][0]["metrics"]["lcp"]["p75"], 90000);
    let (status, body) = h.get_as(&b.read_key, &format!("/api/v1/projects/{}/stats/web-vitals", h.a.project_id)).await;
    assert_eq!(status, 404, "cross-tenant read leaked: {body}");
    let (status, _) = h.get_as(&h.a.ingest_key, "/api/v1/projects/app/stats/web-vitals").await;
    assert!(status == 401 || status == 403, "ingest key read answered {status}");
}

fn mobile_event(name: &str, platform: &str, attrs: Value) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": name, "occurred_at": now_iso(), "platform": platform, "attributes": attrs })
}

/// One `screen_vitals` event as the React Native SDK sends it: the stall metrics are always
/// present (0 = none), `transition` only when the navigation start was marked.
fn screen_view(platform: &str, route: &str, transition: Option<f64>, hang: Option<f64>, js_stall: f64) -> Value {
    let stall = |v: f64| json!({ "value": v, "rating": "good", "count": if v > 0.0 { 1 } else { 0 }, "severe": 0, "total": v });
    let mut a = json!({ "route": route, "view_type": "navigation", "reported_on": "route_change", "js_stall": stall(js_stall) });
    if let Some(t) = transition {
        a["transition"] = json!({ "value": t, "rating": "good" });
    }
    if let Some(hg) = hang {
        a["hang"] = stall(hg);
    }
    mobile_event("screen_vitals", platform, a)
}

#[tokio::test]
async fn mobile_vitals_p75_per_platform_and_route_is_queryable_and_tenant_scoped() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    let start = |platform: &str, kind: &str, metric: &str, v: f64| {
        mobile_event(
            "app_start",
            platform,
            json!({ "start_type": kind, "source": "native", metric: { "value": v, "rating": "good" }, "js_boot": { "value": v / 2.0 } }),
        )
    };
    let mut events: Vec<Value> = Vec::new();
    // iOS /offers/[id]: four views, transition 100..400 → p75 (continuous) = 325; one view hung for 1 s.
    for (t, hang) in [(100.0, 0.0), (200.0, 0.0), (300.0, 0.0), (400.0, 1000.0)] {
        events.push(screen_view("ios", "/offers/[id]", Some(t), Some(hang), 0.0));
    }
    // A view that began on resume: no transition sample, but its stalls count.
    events.push(screen_view("ios", "/offers/[id]", None, Some(0.0), 600.0));
    // The same route on Android is its own row; without the native module there is no `hang` at all.
    events.push(screen_view("android", "/offers/[id]", Some(1500.0), None, 2600.0));
    events.push(screen_view("android", "/offers/[id]", Some(1700.0), None, 2600.0));
    // Hostile shapes and ids: ignored / scrubbed, never an error.
    events.push(mobile_event(
        "screen_vitals",
        "ios",
        json!({ "route": "/users/1234567/settings?tab=x", "transition": { "value": "fast" }, "hang": { "value": -1 }, "js_stall": "n/a" }),
    ));
    // Not mobile: a browser event with the same name, and an ordinary navigation event.
    events.push(mobile_event("screen_vitals", "web", json!({ "route": "/offers/[id]", "transition": { "value": 99999 } })));
    events.push(mobile_event("navigation", "ios", json!({ "to": "/offers/[id]", "transition": { "value": 99999 } })));
    // App starts. iOS cold 800 / 1200 / 6000 → p75 = 3600; a pre-warmed one and a background launch carry no value.
    for v in [800.0, 1200.0, 6000.0] {
        events.push(start("ios", "cold", "cold_start", v));
    }
    events.push(mobile_event("app_start", "ios", json!({ "start_type": "cold", "source": "native", "excluded": "prewarmed", "js_boot": { "value": 300 } })));
    events.push(mobile_event("app_start", "ios", json!({ "start_type": "cold", "source": "native", "excluded": "background_launch" })));
    events.push(start("ios", "warm", "warm_start", 180.0));
    events.push(start("android", "cold", "cold_start", 1900.0));
    events.push(start("android", "warm", "warm_start", 2400.0));
    let ack = h.ingest(events, json!({})).await;
    assert!(ack["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{ack}");
    let (status, _) = h.ingest_as(&b.ingest_key, vec![screen_view("ios", "/offers/[id]", Some(90000.0), Some(0.0), 0.0)], json!({})).await;
    assert_eq!(status, 200);
    h.drain().await;

    let res = h.get("/stats/mobile-vitals?hours=2").await;
    assert_eq!(res["schema_version"], 1);
    assert_eq!(res["truncated"], false);
    assert_eq!(res["coverage"]["percentile"], 75);

    let screens = res["data"]["screens"].as_array().unwrap();
    let keys: Vec<(&str, &str)> = screens.iter().map(|r| (r["platform"].as_str().unwrap(), r["route"].as_str().unwrap())).collect();
    assert_eq!(keys, [("ios", "/offers/[id]"), ("android", "/offers/[id]"), ("ios", "/users/:id/settings")]);
    let ios = &screens[0];
    assert_eq!(ios["views"], 5);
    assert_eq!(ios["metrics"]["transition"], json!({ "p75": 325, "samples": 4, "rating": "needs-improvement" }));
    // hang: 0,0,0,1000,0 → p75 = 0 ("good"), but one of five views did hang.
    assert_eq!(ios["metrics"]["hang"], json!({ "p75": 0, "samples": 5, "affected": 1, "rating": "good" }));
    assert_eq!(ios["metrics"]["js_stall"], json!({ "p75": 0, "samples": 5, "affected": 1, "rating": "good" }));
    let android = &screens[1];
    assert_eq!(android["views"], 2);
    assert_eq!(android["metrics"]["transition"], json!({ "p75": 1650, "samples": 2, "rating": "poor" }));
    assert_eq!(android["metrics"]["js_stall"], json!({ "p75": 2600, "samples": 2, "affected": 2, "rating": "poor" }));
    assert!(android["metrics"].get("hang").is_none(), "a metric nobody measured must be absent, not 0");
    assert_eq!(screens[2]["metrics"], json!({}));

    let starts = res["data"]["app_start"].as_array().unwrap();
    assert_eq!(starts.iter().map(|r| r["platform"].as_str().unwrap()).collect::<Vec<_>>(), ["android", "ios"]);
    let ios = &starts[1];
    assert_eq!((ios["starts"].as_i64(), ios["cold"].as_i64(), ios["warm"].as_i64()), (Some(6), Some(5), Some(1)));
    assert_eq!(ios["excluded"], json!({ "prewarmed": 1, "background_launch": 1 }));
    assert_eq!(ios["metrics"]["cold_start"], json!({ "p75": 3600, "samples": 3, "rating": "needs-improvement" }));
    assert_eq!(ios["metrics"]["warm_start"], json!({ "p75": 180, "samples": 1, "rating": "good" }));
    assert_eq!(ios["metrics"]["js_boot"]["samples"], 5); // three cold, the pre-warmed one, the warm helper's
    assert!(ios["metrics"]["js_boot"].get("rating").is_none());
    assert_eq!(starts[0]["metrics"]["cold_start"], json!({ "p75": 1900, "samples": 1, "rating": "good" }));
    assert_eq!(starts[0]["metrics"]["warm_start"], json!({ "p75": 2400, "samples": 1, "rating": "poor" }));
    assert_eq!(starts[0]["excluded"], json!({}));

    // Platform filter, validated.
    let only = h.get("/stats/mobile-vitals?hours=2&platform=android").await;
    assert_eq!(only["data"]["screens"].as_array().unwrap().len(), 1);
    assert_eq!(only["data"]["app_start"].as_array().unwrap().len(), 1);
    assert_eq!(only["data"]["app_start"][0]["platform"], "android");
    let (status, body) = h.get_as(&h.a.read_key, "/api/v1/projects/app/stats/mobile-vitals?platform=web").await;
    assert_eq!(status, 400, "{body}");

    // Screen cap: the busiest stay, the envelope says the list is cut; app starts are not capped.
    let top = h.get("/stats/mobile-vitals?hours=2&limit=1").await;
    assert_eq!(top["data"]["screens"].as_array().unwrap().len(), 1);
    assert_eq!(top["data"]["screens"][0]["platform"], "ios");
    assert_eq!(top["truncated"], true);
    assert_eq!(top["data"]["app_start"].as_array().unwrap().len(), 2);

    // A window that ends before the events were received is empty, not an error.
    let past = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(h.get(&format!("/stats/mobile-vitals?to={past}&hours=1")).await["data"], json!({ "app_start": [], "screens": [] }));

    // Tenant isolation and key kinds.
    let (status, theirs) = h.get_as(&b.read_key, "/api/v1/projects/app/stats/mobile-vitals").await;
    assert_eq!(status, 200);
    assert_eq!(theirs["data"]["screens"].as_array().unwrap().len(), 1);
    assert_eq!(theirs["data"]["screens"][0]["metrics"]["transition"]["p75"], 90000);
    assert_eq!(theirs["data"]["app_start"], json!([]));
    let (status, body) = h.get_as(&b.read_key, &format!("/api/v1/projects/{}/stats/mobile-vitals", h.a.project_id)).await;
    assert_eq!(status, 404, "cross-tenant read leaked: {body}");
    let (status, _) = h.get_as(&h.a.ingest_key, "/api/v1/projects/app/stats/mobile-vitals").await;
    assert!(status == 401 || status == 403, "ingest key read answered {status}");
}

#[tokio::test]
async fn dashboard_login_cookie_and_csrf() {
    let h = Harness::start().await;
    let hash = argus_server::session::hash_password("correct horse battery").unwrap();
    h.db.create_user(h.a.tenant_id, "admin@example.com", &hash, "owner").await.unwrap();
    h.ingest(vec![stackless_error("app@1", &now_iso())], json!({})).await;
    h.drain().await;

    let login = |email: &str, pw: &str| h.http.post(h.url("/api/v1/auth/login")).json(&json!({"email": email, "password": pw})).send();
    assert_eq!(login("admin@example.com", "wrong password!").await.unwrap().status(), 401);
    assert_eq!(login("nobody@example.com", "correct horse battery").await.unwrap().status(), 401);
    // Form posts (cross-site login CSRF) are refused outright.
    assert_eq!(
        h.http
            .post(h.url("/api/v1/auth/login"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("email=a&password=b")
            .send()
            .await
            .unwrap()
            .status(),
        415
    );

    let res = login("Admin@Example.com", "correct horse battery").await.unwrap();
    assert_eq!(res.status(), 200);
    let set_cookie = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let csrf = res.json::<Value>().await.unwrap()["csrf_token"].as_str().unwrap().to_string();

    let me: Value = h.http.get(h.url("/api/v1/auth/me")).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
    assert_eq!((me["email"].as_str(), me["projects"][0]["slug"].as_str()), (Some("admin@example.com"), Some("app")));
    let issues: Value = h.http.get(h.url("/api/v1/projects/app/issues")).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
    let id = issues["data"][0]["id"].as_str().unwrap();

    // Cookie alone cannot mutate; cookie + CSRF header can.
    let patch = |csrf: Option<&str>| {
        let mut r = h.http.patch(h.url(&format!("/api/v1/projects/app/issues/{id}"))).header("cookie", &cookie).json(&json!({"state": "acknowledged"}));
        if let Some(c) = csrf {
            r = r.header("x-argus-csrf", c);
        }
        r.send()
    };
    assert_eq!(patch(None).await.unwrap().status(), 403);
    assert_eq!(patch(Some("wrong")).await.unwrap().status(), 403);
    assert_eq!(patch(Some(&csrf)).await.unwrap().status(), 200);

    assert_eq!(h.http.post(h.url("/api/v1/auth/logout")).header("cookie", &cookie).send().await.unwrap().status(), 200);
    assert_eq!(h.http.get(h.url("/api/v1/auth/me")).header("cookie", &cookie).send().await.unwrap().status(), 401);

    // Brute force is throttled per e-mail.
    let mut throttled = false;
    for _ in 0..12 {
        throttled |= login("admin@example.com", "wrong password!").await.unwrap().status() == 429;
    }
    assert!(throttled);
}

#[tokio::test]
async fn retention_drops_expired_data_but_keeps_what_is_still_needed() {
    let h = Harness::start().await;
    h.ingest(vec![stackless_error("app@1", &now_iso()), domain("x", json!({"session_id": "0193b2c4-0000-7000-8000-0000000000f1"}))], json!({})).await;
    h.drain().await;
    let retention = argus_storage_postgres::maintenance::Retention::default();
    // Nothing is due yet.
    h.worker.maintenance().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM events").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM event_dedup").await, 2);
    // Fast-forward: 9 days later dedup rows expire, timeline + errors are still inside retention.
    let later = chrono::Utc::now() + chrono::Duration::days(9);
    let r = h.db.retention_tenant(h.a.tenant_id, retention, later).await.unwrap();
    assert_eq!((r.dedup_rows, r.error_events), (2, 0));
    // 31 days later the error projection goes; 100 days later the session aggregate goes.
    let r = h.db.retention_tenant(h.a.tenant_id, retention, chrono::Utc::now() + chrono::Duration::days(31)).await.unwrap();
    assert_eq!(r.error_events, 1);
    let r = h.db.retention_tenant(h.a.tenant_id, retention, chrono::Utc::now() + chrono::Duration::days(100)).await.unwrap();
    assert_eq!(r.sessions, 1);
    // Whole-partition drop: the current week's partition disappears once it is entirely older
    // than the timeline retention, future partitions stay.
    let dropped = h.db.retention_global(retention, chrono::Utc::now() + chrono::Duration::days(22)).await.unwrap();
    assert!(!dropped.is_empty());
    assert_eq!(h.count("SELECT count(*) FROM events").await, 0);
    assert!(h.db.ensure_event_partitions().await.unwrap() >= 1);
}

#[tokio::test]
async fn alerts_fire_once_per_incident_signed_and_only_when_configured() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    let (failing_url, failing_seen) = webhook_receiver(500).await;
    let rules = |key: &str, body: Value| h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(key).json(&body).send();

    // No rule configured: an error creates an issue and nobody is contacted.
    h.ingest(vec![stackless_error("app@1", &now_iso())], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 0);

    assert_eq!(rules(&h.a.read_key, json!({"name": "x", "trigger": "new_issue", "webhook_url": url})).await.unwrap().status(), 403);
    assert_eq!(rules(&h.a.admin_key, json!({"name": "x", "trigger": "new_issue", "webhook_url": "ftp://example.com/x"})).await.unwrap().status(), 400);
    assert_eq!(
        rules(&h.a.admin_key, json!({"name": "x", "trigger": "new_issue", "webhook_url": "https://user:pw@example.com/x"})).await.unwrap().status(),
        400
    );
    let created: Value = rules(&h.a.admin_key, json!({"name": "new issues", "trigger": "new_issue", "webhook_url": url, "cooldown_secs": 3600}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret = created["data"]["signing_secret"].as_str().unwrap().to_string();
    let rule_id = created["data"]["id"].as_str().unwrap().to_string();
    rules(&h.a.admin_key, json!({"name": "regressions", "trigger": "regression", "webhook_url": url})).await.unwrap();
    rules(&h.a.admin_key, json!({"name": "fatal only", "trigger": "new_issue", "webhook_url": url, "min_level": "fatal"})).await.unwrap();
    rules(&h.a.admin_key, json!({"name": "broken receiver", "trigger": "new_issue", "webhook_url": failing_url})).await.unwrap();

    // A storm of the same new error: one message per matching rule, not one per event.
    let mut storm = Vec::new();
    for _ in 0..25 {
        let mut e = stackless_error("app@1", &now_iso());
        e["error_code"] = json!("PAYMENT_DOWN");
        e["subject_id"] = json!("user-secret-id");
        e["exception"]["values"][0]["message"] = json!("payment provider down");
        storm.push(e);
    }
    h.ingest(storm, json!({})).await;
    h.drain().await;
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1, "expected exactly one webhook for the incident");
    let (head, body) = &got[0];
    let payload: Value = serde_json::from_str(body).unwrap();
    assert_eq!((payload["trigger"].as_str(), payload["issue"]["title"].as_str()), (Some("new_issue"), Some("TRPCError: payment provider down")));
    assert!(payload["text"].as_str().unwrap().starts_with("New issue in app #2"));
    assert!(!body.contains("user-secret-id") && !body.contains("frames"), "alerts carry a summary, not user data or stacks");
    // Signature verifies with the secret that was shown once.
    let header =
        |name: &str| head.lines().find_map(|l| l.to_ascii_lowercase().starts_with(name).then(|| l.split_once(':').unwrap().1.trim().to_string())).unwrap();
    let signed = format!("{}.{}", header("x-argus-timestamp"), body);
    let mac = {
        use sha2::{Digest, Sha256};
        let mut block = [0u8; 64];
        // HMAC: keys longer than the block size are hashed first.
        block[..32].copy_from_slice(&Sha256::digest(secret.as_bytes()));
        let inner = Sha256::new().chain_update(block.map(|b| b ^ 0x36)).chain_update(signed.as_bytes()).finalize();
        hex::encode(Sha256::new().chain_update(block.map(|b| b ^ 0x5c)).chain_update(inner).finalize())
    };
    assert_eq!(header("x-argus-signature"), format!("sha256={mac}"));

    // The failing receiver is retried with backoff and ends up visibly dead, without blocking anything.
    assert_eq!(failing_seen.lock().await.len(), 1);
    sqlx::query("UPDATE jobs SET run_at = now(), max_attempts = 2").execute(h.db.pool()).await.unwrap();
    h.drain().await;
    assert_eq!(failing_seen.lock().await.len(), 2);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE state = 'dead' AND response_status = 500").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE state = 'sent'").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM jobs").await, 0);

    // Rule listing never leaks the URL or the secret.
    let (_, list) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    let text = list.to_string();
    assert!(text.contains("\"webhook_host\":\"127.0.0.1\"") && !text.contains("/hook") && !text.contains("whsec_"));
    let (_, deliveries) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/alert-rules/{rule_id}/deliveries")).await;
    assert_eq!(deliveries["data"][0]["state"], "sent");

    // Regression fires the regression rule once.
    let issue = h.get("/issues?q=payment").await["data"][0]["id"].as_str().unwrap().to_string();
    h.http.patch(h.url(&format!("/api/v1/projects/app/issues/{issue}"))).bearer_auth(&h.a.admin_key).json(&json!({"state": "resolved"})).send().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    for _ in 0..3 {
        let mut e = stackless_error("app@1", &now_iso());
        e["error_code"] = json!("PAYMENT_DOWN");
        e["exception"]["values"][0]["message"] = json!("payment provider down");
        h.ingest(vec![e], json!({})).await;
        h.drain().await;
    }
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 2);
    assert!(got[1].1.contains("\"trigger\":\"regression\""));
}

/// Ingest CORS (docs/security.md, "Ingest CORS"): a header the page adds to every `fetch` (a test
/// harness, an extension, a proxy's injected script) must not fail the SDK's preflight; ingest
/// ignores it (never stored); every other route keeps answering no cross-origin request.
#[tokio::test]
async fn ingest_preflight_allows_page_added_headers_and_only_ingest_answers_cors() {
    let h = Harness::start_with_remote_mcp().await;
    let preflight = |path: &str, asked: &str| {
        h.http
            .request(reqwest::Method::OPTIONS, h.url(path))
            .header("origin", "https://shop.example")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", asked)
            .send()
    };
    let res = preflight("/v1/events", "authorization,content-encoding,content-type,x-snk-smoke").await.unwrap();
    assert_eq!(res.status(), 204);
    let hv = |name: &str| res.headers().get(name).map(|v| v.to_str().unwrap().to_string());
    assert_eq!(hv("access-control-allow-origin").as_deref(), Some("*"));
    assert_eq!(hv("access-control-allow-headers").as_deref(), Some("authorization, content-type, content-encoding, x-snk-smoke"));
    assert_eq!(hv("access-control-allow-methods").as_deref(), Some("POST, OPTIONS"));
    assert_eq!(hv("vary").as_deref(), Some("access-control-request-headers"));
    assert_eq!(hv("access-control-max-age").as_deref(), Some("86400"));
    assert_eq!(hv("access-control-allow-credentials"), None);
    // Not a header name, or too many: left out (the browser refuses those, as before).
    let res = preflight("/v1/events", "x-ok, bad name, (x)").await.unwrap();
    assert_eq!(res.headers()["access-control-allow-headers"], "authorization, content-type, content-encoding, x-ok");

    // The send itself, with what a page's wrapper adds: accepted, and the header is nowhere.
    let marker = "zq-header-marker-4471";
    let ev = domain("cors.extra", json!({}));
    let event_id = ev["event_id"].as_str().unwrap().to_string();
    let batch = json!({ "schema_version": 1, "batch_id": Uuid::now_v7(), "sdk": {"name": "e2e", "version": "0"}, "events": [ev] });
    let res = h
        .http
        .post(h.url("/v1/events"))
        .bearer_auth(&h.a.ingest_key)
        .header("origin", "https://shop.example")
        .header("x-snk-smoke", marker)
        .header("x-forwarded-user", marker)
        .json(&batch)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");
    assert!(res.headers().get("access-control-allow-credentials").is_none());
    let stored = h.event(&event_id).await;
    assert_eq!(stored["name"], "cors.extra");
    assert!(!stored.to_string().contains(marker));
    assert_eq!(h.count("SELECT count(*) FROM events e WHERE row_to_json(e)::text LIKE '%zq-header-marker%'").await, 0);

    // Every other route: no CORS answer at all, whatever is asked.
    for path in
        ["/api/v1/projects/app/issues", "/api/v1/auth/login", "/api/v1/auth/me", "/oauth/token", "/oauth/register", "/mcp", "/v1/artifact-sets", "/health"]
    {
        let res = preflight(path, "authorization,content-type,x-snk-smoke").await.unwrap();
        for name in ["access-control-allow-origin", "access-control-allow-headers", "access-control-allow-methods", "access-control-allow-credentials"] {
            assert!(res.headers().get(name).is_none(), "{path} answered {name}: {:?}", res.headers().get(name));
        }
        let res = h.http.get(h.url(path)).header("origin", "https://shop.example").send().await.unwrap();
        assert!(res.headers().get("access-control-allow-origin").is_none(), "{path} GET allowed a foreign origin");
    }
}
