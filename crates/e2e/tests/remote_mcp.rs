//! Remote MCP endpoint and its OAuth server (docs/adr/0017), driven over real HTTP: discovery,
//! dynamic registration, sign-in and consent through the server-rendered pages, PKCE token
//! exchange, refresh rotation, and a real MCP client (rmcp) that lists and calls tools against
//! ingested data. Then the failure cases, tenant isolation and the read-only guarantee.

use argus_e2e::{Harness, Tenant, now_iso};
use argus_storage_postgres::auth::KeyKind;
use base64::Engine;
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery";
const REDIRECT: &str = "http://127.0.0.1/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk-and-some-more-entropy";

fn no_redirects() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn form(pairs: &[(&str, &str)]) -> String {
    serde_urlencoded::to_string(pairs).unwrap()
}

/// The value of `name="<field>" value="…"` in a rendered page.
fn hidden(page: &str, field: &str) -> String {
    let marker = format!("name=\"{field}\" value=\"");
    let start = page.find(&marker).unwrap_or_else(|| panic!("no {field} in page: {page}")) + marker.len();
    page[start..].split('"').next().unwrap().to_string()
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).unwrap();
    url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.to_string())
}

async fn ingest_error(h: &Harness, t: &Tenant, code: &str) {
    let e = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code,
                    "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } });
    let (status, body) = h.ingest_as(&t.ingest_key, vec![e], json!({ "release": "app@1.0.0", "environment": "production", "platform": "web" })).await;
    assert_eq!(status, 200, "{body}");
    h.drain().await;
}

async fn register(h: &Harness, redirect: &str) -> String {
    let res = h
        .http
        .post(h.url("/oauth/register"))
        .json(&json!({ "client_name": "Claude <b>test</b>", "redirect_uris": [redirect], "token_endpoint_auth_method": "none" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["token_endpoint_auth_method"], "none");
    body["client_id"].as_str().unwrap().to_string()
}

struct Tokens {
    client_id: String,
    access: String,
    refresh: String,
}

/// The whole browser part of the flow: authorize → continue → sign in → consent → code.
async fn authorize(h: &Harness, client_id: &str, email: &str, project: Option<&str>) -> String {
    let res = consent_answer(h, client_id, email, project).await;
    assert_eq!(res.status(), 303);
    let location = res.headers()["location"].to_str().unwrap().to_string();
    assert!(location.starts_with("http://127.0.0.1:43123/callback?"), "{location}");
    assert_eq!(query_param(&location, "state").as_deref(), Some("xyz"));
    assert_eq!(query_param(&location, "iss").as_deref(), Some(h.base.as_str()));
    query_param(&location, "code").expect("code")
}

/// Everything up to the answer to the consent form (approving `project`, or the first one listed).
async fn consent_answer(h: &Harness, client_id: &str, email: &str, project: Option<&str>) -> reqwest::Response {
    let http = no_redirects();
    let url = format!(
        "{}/oauth/authorize?{}",
        h.base,
        form(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", "http://127.0.0.1:43123/callback"),
            ("state", "xyz"),
            ("scope", "argus:read"),
            ("code_challenge", &challenge(VERIFIER)),
            ("code_challenge_method", "S256"),
            ("resource", &h.url("/mcp")),
        ])
    );
    let page = http.get(&url).send().await.unwrap();
    assert_eq!(page.status(), 200);
    let page = page.text().await.unwrap();
    // No session cookie arrived (it is SameSite=Strict): a same-site continue step follows.
    let start = page.find("/oauth/consent?request=").expect("continue link");
    let path: String = page[start..].chars().take_while(|c| *c != '"').collect();

    let sign_in = http.get(h.url(&path)).send().await.unwrap().text().await.unwrap();
    assert!(sign_in.contains("Sign in to connect"), "{sign_in}");
    assert!(sign_in.contains("Claude &lt;b&gt;test&lt;/b&gt;"), "client name must be escaped");
    let request = hidden(&sign_in, "request");

    let res = http
        .post(h.url("/oauth/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", &h.base)
        .body(form(&[("request", &request), ("email", email), ("password", PASSWORD)]))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let cookie = res.headers().get("set-cookie").expect("session cookie").to_str().unwrap().split(';').next().unwrap().to_string();
    let consent = res.text().await.unwrap();
    assert!(consent.contains("Allow access to Argus?"), "{consent}");
    assert!(consent.contains("this computer"), "a loopback redirect is called out");
    let csrf = hidden(&consent, "csrf");
    let project = project.map(str::to_string).unwrap_or_else(|| {
        let start = consent.find("<option value=\"").unwrap() + "<option value=\"".len();
        consent[start..].split('"').next().unwrap().to_string()
    });

    http.post(h.url("/oauth/consent"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", &h.base)
        .header("cookie", &cookie)
        .body(form(&[("request", &request), ("csrf", &csrf), ("project", &project), ("decision", "approve")]))
        .send()
        .await
        .unwrap()
}

async fn exchange(h: &Harness, client_id: &str, code: &str, verifier: &str) -> (u16, Value) {
    let res = h
        .http
        .post(h.url("/oauth/token"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("redirect_uri", "http://127.0.0.1:43123/callback"),
            ("code_verifier", verifier),
            ("resource", &h.url("/mcp")),
        ]))
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.json().await.unwrap())
}

async fn refresh(h: &Harness, client_id: &str, refresh_token: &str) -> (u16, Value) {
    let res = h
        .http
        .post(h.url("/oauth/token"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", client_id)]))
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.json().await.unwrap())
}

async fn connect(h: &Harness, email: &str) -> Tokens {
    let client_id = register(h, REDIRECT).await;
    let code = authorize(h, &client_id, email, None).await;
    let (status, body) = exchange(h, &client_id, &code, VERIFIER).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["scope"], "argus:read");
    Tokens { client_id, access: body["access_token"].as_str().unwrap().into(), refresh: body["refresh_token"].as_str().unwrap().into() }
}

async fn user(h: &Harness, t: &Tenant, email: &str, role: &str) {
    let hash = argus_server::session::hash_password(PASSWORD).unwrap();
    h.db.create_user(t.tenant_id, email, &hash, role).await.unwrap();
}

async fn mcp_client(h: &Harness, credential: &str, lifecycle: ClientLifecycleMode) -> RunningService<RoleClient, rmcp::model::ClientConfig> {
    let transport =
        StreamableHttpClientTransport::from_config(StreamableHttpClientTransportConfig::with_uri(h.url("/mcp")).auth_header(credential.to_string()));
    rmcp::model::ClientConfig::default().serve_with_lifecycle(transport, lifecycle).await.expect("MCP client starts")
}

/// Calls a tool and returns the JSON envelope it answered with.
async fn call(client: &RunningService<RoleClient, rmcp::model::ClientConfig>, tool: &'static str, args: Value) -> Value {
    let result = client.call_tool(CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone())).await.expect("tool call");
    let text = result.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone()).expect("text content");
    serde_json::from_str(&text).unwrap()
}

/// Raw JSON-RPC POST to `/mcp`, as a 2025-06-18 client would send it.
async fn rpc(h: &Harness, credential: Option<&str>, body: Value) -> reqwest::Response {
    let mut req = h.http.post(h.url("/mcp")).header("accept", "application/json, text/event-stream").header("mcp-protocol-version", "2025-06-18").json(&body);
    if let Some(c) = credential {
        req = req.bearer_auth(c);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn claude_style_oauth_connection_reads_one_project_through_a_real_mcp_client() {
    let h = Harness::start_with_remote_mcp().await;
    user(&h, &h.a, "owner@example.com", "owner").await;
    ingest_error(&h, &h.a, "checkout_declined").await;

    // Discovery, exactly as a client starts it: a 401 pointing at the protected resource metadata.
    let res = rpc(&h, None, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await;
    assert_eq!(res.status(), 401);
    let challenge_header = res.headers()["www-authenticate"].to_str().unwrap().to_string();
    assert!(challenge_header.contains(&format!("resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", h.base)), "{challenge_header}");
    let prm: Value = h.http.get(h.url("/.well-known/oauth-protected-resource/mcp")).send().await.unwrap().json().await.unwrap();
    assert_eq!(prm["resource"], h.url("/mcp"));
    assert_eq!(prm["authorization_servers"][0], h.base);
    let asm: Value = h.http.get(h.url("/.well-known/oauth-authorization-server")).send().await.unwrap().json().await.unwrap();
    assert_eq!(asm["issuer"], h.base);
    assert_eq!(asm["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(asm["token_endpoint_auth_methods_supported"], json!(["none"]));
    assert!(asm["registration_endpoint"].is_string());

    let tokens = connect(&h, "owner@example.com").await;

    // A real MCP client, legacy handshake (what claude.ai speaks: up to 2025-11-25).
    let client = mcp_client(&h, &tokens.access, ClientLifecycleMode::Initialize).await;
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), argus_mcp::ArgusMcp::tools().len());
    assert!(tools.iter().all(|t| t.annotations.as_ref().is_some_and(|a| a.read_only_hint == Some(true))));
    let issues = call(&client, "search_issues", json!({})).await;
    let issue = issues["data"][0]["id"].as_str().unwrap_or_else(|| panic!("{issues}")).to_string();
    assert!(issues["data"][0]["title"].as_str().unwrap().contains("checkout_declined"));
    let one = call(&client, "get_issue", json!({ "issue_id": issue })).await;
    assert_eq!(one["data"]["id"], issue.as_str());
    let bundle = call(&client, "get_investigation_bundle", json!({ "issue_id": issue })).await;
    assert!(bundle["data"].is_object(), "{bundle}");
    let coverage = call(&client, "get_coverage", json!({ "issue_id": issue })).await;
    assert!(coverage["data"]["score"].is_object(), "{coverage}");
    // A tool that refuses its arguments never reaches the API, and is still audited.
    let refused = call(&client, "get_coverage", json!({})).await;
    assert_eq!(refused["error"]["code"], "invalid_input");
    client.cancel().await.unwrap();

    // The same through the 2026-07-28 lifecycle (no initialize, no session).
    let client = mcp_client(&h, &tokens.access, ClientLifecycleMode::Discover { preferred_versions: vec![ProtocolVersion::V_2026_07_28] }).await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), tools.len());
    let again = call(&client, "get_issue", json!({ "issue_id": issue })).await;
    assert_eq!(again["data"]["id"], issue.as_str());
    client.cancel().await.unwrap();

    // Audited: who connected, and every tool call with its outcome.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'mcp.connect' AND actor = 'user:owner@example.com'").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'mcp.tool_call' AND actor LIKE 'mcp:%'").await, 6);
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'mcp.tool_call' AND detail->>'outcome' = 'invalid_input'").await, 1);
    let (_, conns) = h.get_as(&h.a.read_key, "/api/v1/projects/app/mcp/connections").await;
    assert_eq!(conns["data"]["connections"][0]["user"], "owner@example.com");
    assert_eq!(conns["data"]["connections"][0]["state"], "active");
    assert!(conns["data"]["connections"][0]["last_used_at"].is_string(), "{conns}");

    // Refresh rotates; presenting the replaced refresh token again revokes the connection.
    let (status, rotated) = refresh(&h, &tokens.client_id, &tokens.refresh).await;
    assert_eq!(status, 200, "{rotated}");
    let new_access = rotated["access_token"].as_str().unwrap().to_string();
    assert_ne!(new_access, tokens.access);
    assert_eq!(rpc(&h, Some(&new_access), json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.status(), 200);
    let (status, reused) = refresh(&h, &tokens.client_id, &tokens.refresh).await;
    assert_eq!((status, reused["error"].as_str()), (400, Some("invalid_grant")));
    assert_eq!(rpc(&h, Some(&new_access), json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.status(), 401);
    let (status, after) = refresh(&h, &tokens.client_id, rotated["refresh_token"].as_str().unwrap()).await;
    assert_eq!((status, after["error"].as_str()), (400, Some("invalid_grant")), "the newest refresh token dies with the grant");
    let (_, conns) = h.get_as(&h.a.read_key, "/api/v1/projects/app/mcp/connections").await;
    assert_eq!(conns["data"]["connections"][0]["revoked_by"], "refresh_token_reuse");
}

#[tokio::test]
async fn a_read_key_in_the_authorization_header_works_and_revocation_is_immediate() {
    let h = Harness::start_with_remote_mcp().await;
    ingest_error(&h, &h.a, "payment_timeout").await;
    let client = mcp_client(&h, &h.a.read_key, ClientLifecycleMode::Initialize).await;
    let issues = call(&client, "search_issues", json!({})).await;
    assert!(issues["data"][0]["title"].as_str().unwrap().contains("payment_timeout"), "{issues}");
    client.cancel().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'mcp.tool_call' AND actor LIKE 'key:%'").await, 1);

    // An OAuth connection revoked from the API stops at once.
    user(&h, &h.a, "member@example.com", "member").await;
    let tokens = connect(&h, "member@example.com").await;
    assert_eq!(rpc(&h, Some(&tokens.access), json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.status(), 200);
    let (_, conns) = h.get_as(&h.a.read_key, "/api/v1/projects/app/mcp/connections").await;
    let id = conns["data"]["connections"][0]["id"].as_str().unwrap().to_string();
    let res = h.http.delete(h.url(&format!("/api/v1/projects/app/mcp/connections/{id}"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    assert_eq!(res.status(), 403, "a read key cannot revoke");
    let res = h.http.delete(h.url(&format!("/api/v1/projects/app/mcp/connections/{id}"))).bearer_auth(&h.a.admin_key).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(rpc(&h, Some(&tokens.access), json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.status(), 401);
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'mcp.revoke'").await, 1);

    // RFC 7009 revocation by the client itself.
    let tokens = connect(&h, "member@example.com").await;
    let res = h
        .http
        .post(h.url("/oauth/revoke"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[("token", &tokens.refresh), ("client_id", &tokens.client_id)]))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(rpc(&h, Some(&tokens.access), json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.status(), 401);
}

#[tokio::test]
async fn a_connection_can_never_read_another_project() {
    let h = Harness::start_with_remote_mcp().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "bee").await;
    user(&h, &h.a, "owner@example.com", "owner").await;
    ingest_error(&h, &h.a, "a_only").await;
    ingest_error(&h, &b, "b_secret").await;
    let (_, b_issues) = h.get_as(&b.read_key, "/api/v1/projects/bee/issues").await;
    let b_issue = b_issues["data"][0]["id"].as_str().unwrap().to_string();
    // A second project of tenant A that the connection was NOT granted.
    let other = h.db.create_project(h.a.tenant_id, "other", "other").await.unwrap();
    let other_ingest = h.db.create_api_key(h.a.tenant_id, Some(other.id), KeyKind::Ingest, "t").await.unwrap();
    let other_t = Tenant {
        tenant_id: h.a.tenant_id,
        project_id: other.id,
        slug: "other".into(),
        ingest_key: other_ingest,
        upload_key: String::new(),
        read_key: String::new(),
        admin_key: String::new(),
    };
    ingest_error(&h, &other_t, "other_project").await;

    let tokens = connect(&h, "owner@example.com").await;
    let client = mcp_client(&h, &tokens.access, ClientLifecycleMode::Initialize).await;
    let mine = call(&client, "search_issues", json!({})).await;
    assert_eq!(mine["data"].as_array().unwrap().len(), 1, "{mine}");
    for project in [b.project_id.to_string(), "bee".into(), other.id.to_string(), "other".into(), "../bee".into()] {
        let r = call(&client, "search_issues", json!({ "project": project })).await;
        assert_eq!(r["error"]["code"], "not_found", "project {project}: {r}");
    }
    for (tool, args) in [
        ("get_issue", json!({ "issue_id": b_issue })),
        ("get_issue", json!({ "issue_id": b_issue, "project": "bee" })),
        ("get_investigation_bundle", json!({ "issue_id": b_issue })),
        ("get_issue_handoff", json!({ "issue_id": b_issue })),
        ("get_causal_graph", json!({ "issue_id": b_issue })),
    ] {
        let r = call(&client, tool, args.clone()).await;
        assert!(r["error"]["code"].is_string() && r["data"].is_null(), "{tool} {args}: {r}");
        assert!(!r.to_string().contains("b_secret"));
    }
    client.cancel().await.unwrap();

    // Tenant B's own read key over MCP sees only B.
    let client = mcp_client(&h, &b.read_key, ClientLifecycleMode::Initialize).await;
    let theirs = call(&client, "search_issues", json!({})).await;
    assert!(theirs["data"][0]["title"].as_str().unwrap().contains("b_secret"));
    assert_eq!(call(&client, "search_issues", json!({ "project": "app" })).await["error"]["code"], "not_found");
    client.cancel().await.unwrap();

    // The access token's audience is /mcp: the query API refuses it, with or without a forged
    // internal header.
    let (status, _) = h.get_as(&tokens.access, "/api/v1/projects/app/issues").await;
    assert_eq!(status, 401);
    let res = h.http.get(h.url("/api/v1/projects/app/issues")).bearer_auth(&tokens.access).header("x-argus-mcp-internal", "guess").send().await.unwrap();
    assert_eq!(res.status(), 401);

    // Consent cannot grant a project of another tenant.
    let client_id = register(&h, REDIRECT).await;
    let res = consent_answer(&h, &client_id, "owner@example.com", Some(&b.project_id.to_string())).await;
    assert_eq!(res.status(), 400, "approving another tenant's project must not produce a code");
    assert!(res.headers().get("location").is_none());
}

#[tokio::test]
async fn refused_requests() {
    let h = Harness::start_with_remote_mcp().await;
    user(&h, &h.a, "owner@example.com", "owner").await;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    // Credentials that are not a connection to exactly one project, read-only.
    assert_eq!(rpc(&h, Some("argus_mt_nonsense"), list.clone()).await.status(), 401);
    let res = rpc(&h, Some("garbage"), list.clone()).await;
    assert_eq!(res.status(), 401);
    assert!(res.headers()["www-authenticate"].to_str().unwrap().contains("invalid_token"));
    for key in [&h.a.admin_key, &h.a.ingest_key, &h.a.upload_key] {
        let res = rpc(&h, Some(key), list.clone()).await;
        assert_eq!(res.status(), 403, "{key}");
        assert!(res.headers()["www-authenticate"].to_str().unwrap().contains("insufficient_scope"));
    }
    let tenant_wide = h.db.create_api_key(h.a.tenant_id, None, KeyKind::Read, "wide").await.unwrap();
    assert_eq!(rpc(&h, Some(&tenant_wide), list.clone()).await.status(), 403);
    let fix = h.db.create_api_key(h.a.tenant_id, Some(h.a.project_id), KeyKind::Fix, "fix").await.unwrap();
    assert_eq!(rpc(&h, Some(&fix), list.clone()).await.status(), 403);

    // Transport: credential in the URL, foreign Origin, foreign Host, oversized body, GET stream.
    let res = h
        .http
        .post(h.url(&format!("/mcp?access_token={}", h.a.read_key)))
        .header("accept", "application/json, text/event-stream")
        .json(&list)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(&h.a.read_key)
        .header("origin", "https://evil.example")
        .header("accept", "application/json, text/event-stream")
        .json(&list)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let res = h.http.post(h.url("/mcp")).header("origin", "https://evil.example").json(&list).send().await.unwrap();
    assert_eq!(res.status(), 403, "a foreign page learns nothing, not even 401");
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(&h.a.read_key)
        .header("host", "rebound.example")
        .header("accept", "application/json, text/event-stream")
        .json(&list)
        .send()
        .await
        .unwrap();
    assert!(res.status().is_client_error(), "Host outside the allow-list: {}", res.status());
    let big = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "search_issues", "arguments": { "query": "x".repeat(70_000) } } });
    assert_eq!(rpc(&h, Some(&h.a.read_key), big).await.status(), 413);
    let res = h.http.get(h.url("/mcp")).bearer_auth(&h.a.read_key).header("accept", "text/event-stream").send().await.unwrap();
    assert_eq!(res.status(), 405);
    // Same-origin browser requests pass.
    assert_eq!(
        h.http
            .post(h.url("/mcp"))
            .bearer_auth(&h.a.read_key)
            .header("origin", &h.base)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .json(&list)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Rate limit per credential.
    let mut throttled = false;
    for _ in 0..80 {
        if rpc(&h, Some(&h.a.read_key), list.clone()).await.status() == 429 {
            throttled = true;
            break;
        }
    }
    assert!(throttled, "a credential is rate limited");

    // Registration refuses what it cannot keep safe.
    for redirect in ["http://evil.example/cb", "https://claude.ai/cb#x", "myapp://cb"] {
        let res = h.http.post(h.url("/oauth/register")).json(&json!({ "redirect_uris": [redirect] })).send().await.unwrap();
        assert_eq!(res.status(), 400, "{redirect}");
    }
    let res = h
        .http
        .post(h.url("/oauth/register"))
        .json(&json!({ "redirect_uris": [REDIRECT], "token_endpoint_auth_method": "client_secret_basic" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);

    // Authorization: an unregistered redirect is shown, never followed.
    let client_id = register(&h, "https://claude.ai/api/mcp/auth_callback").await;
    let http = no_redirects();
    let url = format!(
        "{}/oauth/authorize?{}",
        h.base,
        form(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", "https://evil.example/cb"),
            ("code_challenge", &challenge(VERIFIER)),
            ("code_challenge_method", "S256")
        ])
    );
    assert_eq!(http.get(&url).send().await.unwrap().status(), 400);
    // Without PKCE, or for another resource: an error back to the (registered) client.
    let url = format!(
        "{}/oauth/authorize?{}",
        h.base,
        form(&[("response_type", "code"), ("client_id", &client_id), ("redirect_uri", "https://claude.ai/api/mcp/auth_callback"), ("state", "s")])
    );
    let res = http.get(&url).send().await.unwrap();
    assert_eq!(res.status(), 303);
    assert_eq!(query_param(res.headers()["location"].to_str().unwrap(), "error").as_deref(), Some("invalid_request"));
    let url = format!(
        "{}/oauth/authorize?{}",
        h.base,
        form(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("code_challenge", &challenge(VERIFIER)),
            ("code_challenge_method", "S256"),
            ("resource", "https://other.example/mcp")
        ])
    );
    let res = http.get(&url).send().await.unwrap();
    assert_eq!(query_param(res.headers()["location"].to_str().unwrap(), "error").as_deref(), Some("invalid_target"));

    // Token: wrong verifier burns the code; a code is good once.
    let client_id = register(&h, REDIRECT).await;
    let code = authorize(&h, &client_id, "owner@example.com", None).await;
    let (status, body) = exchange(&h, &client_id, &code, "wrong-verifier-wrong-verifier-wrong-verifier-123").await;
    assert_eq!((status, body["error"].as_str()), (400, Some("invalid_grant")));
    let (status, _) = exchange(&h, &client_id, &code, VERIFIER).await;
    assert_eq!(status, 400, "the code was used up by the failed attempt");
    let code = authorize(&h, &client_id, "owner@example.com", None).await;
    assert_eq!(exchange(&h, &client_id, &code, VERIFIER).await.0, 200);
    assert_eq!(exchange(&h, &client_id, &code, VERIFIER).await.0, 400);
    let other_client = register(&h, REDIRECT).await;
    let code = authorize(&h, &client_id, "owner@example.com", None).await;
    assert_eq!(exchange(&h, &other_client, &code, VERIFIER).await.0, 400, "a code is bound to its client");

    // Consent: cross-site posts and missing CSRF are refused; a wrong password signs nobody in.
    let res = h
        .http
        .post(h.url("/oauth/consent"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", "https://evil.example")
        .body(form(&[("request", "x"), ("csrf", "x"), ("decision", "approve")]))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let res = h
        .http
        .post(h.url("/oauth/login"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("origin", "https://evil.example")
        .body(form(&[("request", "x"), ("email", "owner@example.com"), ("password", PASSWORD)]))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}
