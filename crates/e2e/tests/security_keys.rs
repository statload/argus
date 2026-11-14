//! G17 — credentials and sensitive administrative actions: what each key kind may do on its own
//! project, that revocation, expiry, rotation and removing a user take effect on the next request
//! in a server that already used the credential (its caches are warm), and that every such action
//! leaves an audit row naming who, when and what — never a secret.

use argus_e2e::{Harness, now_iso};
use argus_storage_postgres::auth::KeyKind;
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery";

async fn get(h: &Harness, key: &str, path: &str) -> u16 {
    h.http.get(h.url(path)).bearer_auth(key).send().await.unwrap().status().as_u16()
}

fn event() -> Vec<Value> {
    vec![json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "x", "occurred_at": now_iso() })]
}

/// A second process with database access (the `argus keys` / `argus users` CLI) changed a
/// credential; the running server learns nothing about it except through the database.
#[tokio::test]
async fn revocation_expiry_and_rotation_take_effect_on_the_next_request() {
    let h = Harness::start().await;
    let a = &h.a;
    let issues = "/api/v1/projects/app/issues";
    for kind in [KeyKind::Read, KeyKind::Admin, KeyKind::Fix] {
        let key = h.db.issue_api_key(a.tenant_id, a.project_id, kind, "t", None, "operator:cli").await.unwrap();
        // Used once: whatever the server caches about it is now warm.
        assert_eq!(get(&h, &key, issues).await, 200);
        assert_eq!(h.db.revoke_api_key_as(a.tenant_id, &key[..17], "operator:cli").await.unwrap(), 1);
        assert_eq!(get(&h, &key, issues).await, 401, "a revoked {} key still works", kind.as_str());
    }
    let upload = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Upload, "t", None, "operator:cli").await.unwrap();
    assert_eq!(get(&h, &upload, "/v1/artifact-sets/none").await, 404);
    h.db.revoke_api_key_as(a.tenant_id, &upload[..17], "operator:cli").await.unwrap();
    assert_eq!(get(&h, &upload, "/v1/artifact-sets/none").await, 401, "a revoked upload key still works");

    // Expiry: an expired key is refused like a revoked one.
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    let expired = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Read, "t", Some(past), "operator:cli").await.unwrap();
    assert_eq!(get(&h, &expired, issues).await, 401);
    let expired_ingest = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Ingest, "t", Some(past), "operator:cli").await.unwrap();
    assert_eq!(h.ingest_as(&expired_ingest, event(), json!({})).await.0, 401);
    // The project's ingest diagnosis says why: expired, not "a key of the wrong kind".
    h.server.ledger.flush(&h.db).await.unwrap();
    assert!(h.count("SELECT count(*) FROM ingest_rejections WHERE reason = 'expired_key:ingest'").await > 0);
    assert_eq!(h.count("SELECT count(*) FROM ingest_rejections WHERE reason = 'wrong_key_kind:ingest'").await, 0);

    // Rotation with a grace period: both keys work, the old one only until it expires.
    let old = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Read, "ci", None, "operator:cli").await.unwrap();
    assert_eq!(get(&h, &old, issues).await, 200);
    let new = h.db.rotate_api_key(a.tenant_id, &old[..17], chrono::Duration::hours(1), "operator:cli").await.unwrap().unwrap();
    assert_eq!((get(&h, &old, issues).await, get(&h, &new, issues).await), (200, 200));
    // Rotating again without grace ends the old key now; a second rotation never extends it.
    assert!(h.db.rotate_api_key(a.tenant_id, &old[..17], chrono::Duration::days(30), "operator:cli").await.unwrap().is_some());
    let listed = h.db.list_api_keys(a.tenant_id, Some(a.project_id)).await.unwrap();
    let row = listed.iter().find(|k| k.prefix == old[..17]).unwrap();
    assert!(row.expires_at.unwrap() < chrono::Utc::now() + chrono::Duration::hours(2), "a second rotation extended the old key: {row:?}");
    let newest = h.db.list_api_keys(a.tenant_id, Some(a.project_id)).await.unwrap();
    assert_eq!(newest.iter().filter(|k| k.name == "ci").count(), 3);
    let zero = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Read, "z", None, "operator:cli").await.unwrap();
    assert_eq!(get(&h, &zero, issues).await, 200);
    let replacement = h.db.rotate_api_key(a.tenant_id, &zero[..17], chrono::Duration::zero(), "operator:cli").await.unwrap().unwrap();
    assert_eq!((get(&h, &zero, issues).await, get(&h, &replacement, issues).await), (401, 200));
    // A key of another tenant cannot be revoked or rotated from this one.
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    assert_eq!(h.db.revoke_api_key_as(a.tenant_id, &b.read_key[..17], "operator:cli").await.unwrap(), 0);
    assert!(h.db.rotate_api_key(a.tenant_id, &b.read_key[..17], chrono::Duration::zero(), "operator:cli").await.unwrap().is_none());
    assert_eq!(get(&h, &b.read_key, issues).await, 200);

    // Every lifecycle step is on record, and no record carries a token.
    let audit = h.db.list_audit(a.tenant_id, None, 1000).await.unwrap();
    let actions: Vec<&str> = audit.iter().filter_map(|r| r["action"].as_str()).collect();
    for wanted in ["key.create", "key.revoke", "key.rotate"] {
        assert!(actions.contains(&wanted), "{wanted} not audited: {actions:?}");
    }
    let text = serde_json::to_string(&audit).unwrap();
    for token in [&old, &new, &zero, &replacement, &upload, &expired] {
        assert!(!text.contains(&token[17..]), "the audit log holds a token");
    }
    assert!(audit.iter().all(|r| r["actor"] == "operator:cli"), "{audit:?}");
}

#[tokio::test]
async fn removing_a_user_ends_their_dashboard_and_mcp_access_at_once() {
    let h = Harness::start_with_remote_mcp().await;
    let a = &h.a;
    let email = "leaver@example.com";
    let hash = argus_server::session::hash_password(PASSWORD).unwrap();
    h.db.create_user(a.tenant_id, email, &hash, "member").await.unwrap();
    let res = h.http.post(h.url("/api/v1/auth/login")).json(&json!({ "email": email, "password": PASSWORD })).send().await.unwrap();
    let cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let dashboard = |cookie: String| {
        let h = &h;
        async move { h.http.get(h.url("/api/v1/projects/app/issues")).header("cookie", cookie).send().await.unwrap().status().as_u16() }
    };
    assert_eq!(dashboard(cookie.clone()).await, 200);

    // An MCP connection the user approved, used once (warm).
    let user = h.db.find_user_by_email(email).await.unwrap().unwrap().0;
    let access = format!("argus_mt_{}", Uuid::new_v4().simple());
    let now = chrono::Utc::now();
    h.db.create_mcp_grant(
        &argus_storage_postgres::mcp::NewGrant {
            tenant_id: a.tenant_id,
            project_id: a.project_id,
            user_id: user,
            client_id: "c",
            client_name: "c",
            redirect_uri: "http://127.0.0.1/cb",
            scope: "argus:read",
            resource: &h.url("/mcp"),
        },
        &argus_storage_postgres::mcp::IssuedTokens {
            access_token: &access,
            access_expires_at: now + chrono::Duration::hours(1),
            refresh_token: &format!("argus_mr_{}", Uuid::new_v4().simple()),
            refresh_expires_at: now + chrono::Duration::days(1),
        },
    )
    .await
    .unwrap();
    let mcp = |token: String| {
        let h = &h;
        async move {
            h.http
                .post(h.url("/mcp"))
                .bearer_auth(token)
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18")
                .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(mcp(access.clone()).await, 200);

    assert!(h.db.remove_membership(a.tenant_id, email, "operator:cli").await.unwrap());
    assert_eq!(dashboard(cookie.clone()).await, 404, "a removed user's session still reaches the project");
    assert_eq!(mcp(access.clone()).await, 401, "a removed user's MCP connection still works");

    // Signing out everywhere ends every session of a user who is still a member.
    h.db.create_user(a.tenant_id, email, &hash, "member").await.unwrap();
    let res = h.http.post(h.url("/api/v1/auth/login")).json(&json!({ "email": email, "password": PASSWORD })).send().await.unwrap();
    let cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    assert_eq!(dashboard(cookie.clone()).await, 200);
    assert_eq!(h.db.revoke_user_sessions(email, "operator:cli").await.unwrap(), 2);
    assert_eq!(dashboard(cookie).await, 401);

    let audit = h.db.list_audit(a.tenant_id, None, 100).await.unwrap();
    let actions: Vec<&str> = audit.iter().filter_map(|r| r["action"].as_str()).collect();
    assert!(actions.contains(&"user.remove") && actions.contains(&"user.sessions_revoke"), "{actions:?}");
}

/// What an upload key does to a project's symbolication and suspect commits is on record.
#[tokio::test]
async fn uploads_that_change_what_events_resolve_to_are_audited() {
    let h = Harness::start().await;
    let manifest = json!({ "schema_version": 1, "artifact_set_id": "web-1", "platform": "web", "release": "web@1",
                           "files": [{ "kind": "js_bundle", "name": "/a.js", "sha256": "", "size": 0 }] });
    h.upload_set(&h.a, manifest, &[("/a.js", b"x=1".to_vec())]).await;
    let sha = |c: char| c.to_string().repeat(40);
    let body = json!({ "schema_version": 1, "head_sha": sha('a'), "base_sha": null, "platform": "web", "environment": "production", "path_prefix": "",
                       "identity": "name", "range": { "complete": false },
                       "commits": [{ "sha": sha('a'), "parents": [], "author": { "name": "D", "email": "d@example.com" }, "committed_at": "2026-11-13T10:00:00Z",
                                     "subject": "s", "files": [] }] });
    let res = h.http.post(h.url("/v1/releases/web@1/commits")).bearer_auth(&h.a.upload_key).json(&body).send().await.unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    let audit = h.db.list_audit(h.a.tenant_id, Some(h.a.project_id), 100).await.unwrap();
    let actions: Vec<&str> = audit.iter().filter_map(|r| r["action"].as_str()).collect();
    for wanted in ["artifact_set.create", "artifact_set.finalize", "release_commits.upload"] {
        assert!(actions.contains(&wanted), "{wanted} not audited: {actions:?}");
    }
    assert!(audit.iter().all(|r| r["actor"].as_str().is_some_and(|a| a.starts_with("key:"))), "{audit:?}");
    assert!(!serde_json::to_string(&audit).unwrap().contains(&h.a.upload_key[17..]));
}

/// Least privilege on the key's own project: each kind reaches exactly its gates.
#[tokio::test]
async fn each_key_kind_reaches_only_its_own_gates() {
    let h = Harness::start().await;
    let a = &h.a;
    let fix = h.db.create_api_key(a.tenant_id, Some(a.project_id), KeyKind::Fix, "t").await.unwrap();
    let issue = Uuid::now_v7();
    // (method, path, body, kinds that pass the gate)
    let cases: Vec<(&str, String, Option<Value>, &[&str])> = vec![
        ("GET", "/api/v1/projects/app/issues".into(), None, &["read", "admin", "fix"]),
        ("PATCH", format!("/api/v1/projects/app/issues/{issue}"), Some(json!({ "state": "acknowledged" })), &["admin"]),
        ("POST", "/api/v1/projects/app/subjects/delete".into(), Some(json!({ "subject_id": "s" })), &["admin"]),
        ("PUT", "/api/v1/projects/app/settings/ingest".into(), Some(json!({})), &["admin"]),
        ("GET", "/api/v1/projects/app/jobs/dead".into(), None, &["admin"]),
        ("GET", "/api/v1/projects/app/jobs/metrics".into(), None, &["admin"]),
        ("POST", format!("/api/v1/projects/app/issues/{issue}/fix-attempts"), Some(json!({ "pr_url": "https://github.com/a/b/pull/1" })), &["admin", "fix"]),
        ("GET", "/v1/artifact-sets/none".into(), None, &["upload", "admin"]),
        ("GET", "/v1/releases/web@1/commits".into(), None, &["upload", "admin"]),
    ];
    let keys = [
        ("ingest", a.ingest_key.as_str()),
        ("upload", a.upload_key.as_str()),
        ("read", a.read_key.as_str()),
        ("admin", a.admin_key.as_str()),
        ("fix", fix.as_str()),
    ];
    for (method, path, body, allowed) in &cases {
        for (kind, key) in keys {
            let mut req = h.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), h.url(path)).bearer_auth(key);
            if let Some(b) = body {
                req = req.json(b);
            }
            let status = req.send().await.unwrap().status().as_u16();
            if allowed.contains(&kind) {
                assert!(status != 401 && status != 403, "{kind} key refused on {method} {path}: {status}");
            } else {
                assert_eq!(status, 403, "{kind} key on {method} {path}");
            }
        }
        // No key and a made-up key: 401.
        let mut req = h.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), h.url(path));
        if let Some(b) = body {
            req = req.json(b);
        }
        let status = req.send().await.unwrap().status().as_u16();
        assert_eq!(status, 401, "{method} {path} without a credential");
    }
    // The ingest key accepts events and nothing else; no other kind can ingest.
    for (kind, key) in keys {
        let status = h.ingest_as(key, event(), json!({})).await.0;
        assert_eq!(status == 200, kind == "ingest", "{kind} key on ingest: {status}");
    }
}
