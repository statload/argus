//! G17 — tenant and project isolation through every route, every MCP tool, the worker and every
//! table, with the inventory enumerated mechanically so that a new route, tool or table without a
//! verdict fails here.
//!
//! Attackers: a tenant B with a project of the same slug (`app`), its read / admin / fix / upload /
//! ingest keys, an OAuth MCP connection and a dashboard owner; and a second project (`other`) of
//! the victim's own tenant with the same set of keys. The victim is project `app` of tenant A.
//!
//! For every route each attacker credential is tried with the victim's project (slug and id) and
//! with its own project, each time with the victim's real object ids and with random ids of the
//! same shape. The victim-id answer must equal the random-id answer (after the ids themselves are
//! replaced by placeholders, and ignoring the leaves that differ between two random-id answers:
//! timestamps, fresh ids), and must contain no victim marker or victim id the request did not
//! carry. A route reached with a body or path the handler refuses would pass that vacuously, so
//! every route is also called by the victim itself at the end and must succeed there.
//!
//! The scenario runs twice: with the schema owned by the cluster's superuser, and owned by a
//! plain role (managed Postgres), where FORCE row level security also binds the owner.

use argus_e2e::{Harness, Options, Tenant, now_iso};
use argus_server::ServerConfig;
use argus_server::triage::fake::FakeProvider;
use argus_server::triage::{Availability, PriceTable, TriageRuntime};
use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use argus_worker::WorkerConfig;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use uuid::Uuid;

/// Appears only in the victim's captured text and settings, never in any request: an answer that
/// contains it leaked.
const MARK: &str = "zq9mark";

// =============================================================================================
// Inventory: routes
// =============================================================================================

/// What a route accepts, and so how it is probed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    /// No credential, no tenant data.
    Public,
    /// Public ingest key: selects a project, nothing else.
    Ingest,
    /// Upload or admin key bound to one project; the project comes from the key.
    Upload,
    /// Project in the path; read / admin / fix key, MCP token (internal only) or dashboard session.
    Read,
    /// Project in the path; admin key or dashboard writer (+ CSRF).
    Write,
    /// Project in the path; fix or admin key, or dashboard writer.
    Fix,
    /// A build pipeline's route (deploy/routes.tsv class `pipeline`, docs/adr/0038): like `Read`,
    /// and the project's upload key too.
    Pipeline,
    /// A build pipeline's report: like `Fix`, and the project's upload key too.
    PipelineFix,
    /// Dashboard sign-in itself.
    Session,
    /// The OAuth authorization server of remote MCP.
    OAuth,
    /// The remote MCP endpoint: probed tool by tool.
    Mcp,
}

struct Route {
    method: &'static str,
    path: &'static str,
    gate: Gate,
    /// For routes outside the project matrix: why, and which test covers them instead.
    note: &'static str,
}

const fn r(method: &'static str, path: &'static str, gate: Gate) -> Route {
    Route { method, path, gate, note: "" }
}

const fn x(method: &'static str, path: &'static str, gate: Gate, note: &'static str) -> Route {
    Route { method, path, gate, note }
}

const P: &str = "/api/v1/projects/{project}";

/// Every route the server serves. `every_route_in_the_source_is_in_the_inventory` keeps this
/// equal to the `.route(…)` calls in `crates/server/src`.
static ROUTES: &[Route] = &[
    x("GET", "/health", Gate::Public, "liveness, no data"),
    x("GET", "/ready", Gate::Public, "schema version only; Caddy answers 404 publicly"),
    x("GET", "/metrics", Gate::Public, "process counters (project ids on drop counters); Caddy answers 404 publicly"),
    x("POST", "/v1/events", Gate::Ingest, "the project comes from the key; probed by the pollution phase"),
    x("OPTIONS", "/v1/events", Gate::Public, "CORS preflight, no data"),
    r("POST", "/v1/artifact-sets", Gate::Upload),
    r("GET", "/v1/artifact-sets/{set_id}", Gate::Upload),
    r("POST", "/v1/artifact-sets/{set_id}/finalize", Gate::Upload),
    r("PUT", "/v1/artifact-sets/{set_id}/files/{sha256}", Gate::Upload),
    r("GET", "/v1/releases/{release}/commits", Gate::Upload),
    r("POST", "/v1/releases/{release}/commits", Gate::Upload),
    x("POST", "/api/v1/auth/login", Gate::Session, "e-mail + password; product.rs::dashboard_login_cookie_and_csrf"),
    x("POST", "/api/v1/auth/logout", Gate::Session, "ends the caller's own session only"),
    x("GET", "/api/v1/auth/me", Gate::Session, "probed: lists only the caller's projects"),
    x("GET", "/api/v1/projects", Gate::Session, "probed: lists only the caller's projects"),
    r("GET", "/api/v1/projects/{project}/issues", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}", Gate::Read),
    r("PATCH", "/api/v1/projects/{project}/issues/{issue}", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/events", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/bundle", Gate::Read),
    r("GET", "/api/v1/projects/{project}/events/{event_id}", Gate::Read),
    r("GET", "/api/v1/projects/{project}/sessions", Gate::Read),
    r("GET", "/api/v1/projects/{project}/sessions/{session_id}/timeline", Gate::Read),
    r("GET", "/api/v1/projects/{project}/traces/{trace_id}", Gate::Read),
    r("GET", "/api/v1/projects/{project}/operations/{operation_id}", Gate::Read),
    r("GET", "/api/v1/projects/{project}/releases", Gate::Read),
    r("GET", "/api/v1/projects/{project}/releases/compare", Gate::Read),
    r("GET", "/api/v1/projects/{project}/artifact-sets/{set_id}", Gate::Read),
    r("GET", "/api/v1/projects/{project}/health/sdk", Gate::Read),
    r("GET", "/api/v1/projects/{project}/stats/errors", Gate::Read),
    r("GET", "/api/v1/projects/{project}/stats/web-vitals", Gate::Read),
    r("GET", "/api/v1/projects/{project}/stats/mobile-vitals", Gate::Read),
    r("POST", "/api/v1/projects/{project}/subjects/delete", Gate::Write),
    r("GET", "/api/v1/projects/{project}/alert-rules", Gate::Read),
    r("POST", "/api/v1/projects/{project}/alert-rules", Gate::Write),
    // Before PATCH (which disables the rule) and DELETE: the victim's own test message must be possible.
    r("POST", "/api/v1/projects/{project}/alert-rules/{rule_id}/test", Gate::Write),
    // Digest / quiet hours of the rule (docs/adr/0041), before the rule is changed or deleted.
    r("GET", "/api/v1/projects/{project}/alert-rules/{rule_id}/delivery", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/alert-rules/{rule_id}/delivery", Gate::Write),
    r("PATCH", "/api/v1/projects/{project}/alert-rules/{rule_id}", Gate::Write),
    r("DELETE", "/api/v1/projects/{project}/alert-rules/{rule_id}", Gate::Write),
    r("GET", "/api/v1/projects/{project}/alert-rules/{rule_id}/deliveries", Gate::Read),
    r("GET", "/api/v1/projects/{project}/monitors", Gate::Read),
    r("POST", "/api/v1/projects/{project}/monitors", Gate::Write),
    r("DELETE", "/api/v1/projects/{project}/monitors/{slug}", Gate::Write),
    r("GET", "/api/v1/projects/{project}/settings/ingest", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/settings/ingest", Gate::Write),
    // Noise and budget controls (docs/adr/0041); DELETE before PUT, so the victim's rows exist at the end.
    r("GET", "/api/v1/projects/{project}/settings/event-budget", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/settings/event-budget", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/mute", Gate::Read),
    r("DELETE", "/api/v1/projects/{project}/issues/{issue}/mute", Gate::Write),
    r("PUT", "/api/v1/projects/{project}/issues/{issue}/mute", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/sampling", Gate::Read),
    r("DELETE", "/api/v1/projects/{project}/issues/{issue}/sampling", Gate::Write),
    r("PUT", "/api/v1/projects/{project}/issues/{issue}/sampling", Gate::Write),
    // The "Noise and budget" view and dismissing one of its suggestions (docs/adr/0041).
    r("GET", "/api/v1/projects/{project}/noise", Gate::Read),
    r("POST", "/api/v1/projects/{project}/noise/suggestions/{suggestion}/dismiss", Gate::Write),
    r("DELETE", "/api/v1/projects/{project}/noise/suggestions/{suggestion}/dismiss", Gate::Write),
    r("GET", "/api/v1/projects/{project}/stats/ingest-drops", Gate::Read),
    r("GET", "/api/v1/projects/{project}/stats/flood", Gate::Read),
    r("GET", "/api/v1/projects/{project}/priorities", Gate::Read),
    r("GET", "/api/v1/projects/{project}/settings/triage", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/settings/triage", Gate::Write),
    r("GET", "/api/v1/projects/{project}/settings/grouping", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/settings/grouping", Gate::Write),
    r("GET", "/api/v1/projects/{project}/settings/repro", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/settings/repro", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/triage", Gate::Read),
    r("POST", "/api/v1/projects/{project}/issues/{issue}/triage", Gate::Write),
    r("GET", "/api/v1/projects/{project}/jobs/dead", Gate::Write),
    r("GET", "/api/v1/projects/{project}/jobs/metrics", Gate::Write),
    r("GET", "/api/v1/projects/{project}/alarms", Gate::Write),
    r("POST", "/api/v1/projects/{project}/jobs/{id}/rerun", Gate::Write),
    r("GET", "/api/v1/projects/{project}/releases/{release}/regressions", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/impact", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/fix-verification", Gate::Read),
    r("GET", "/api/v1/projects/{project}/fix-verifications", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/handoff", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/fix-attempts", Gate::Read),
    r("POST", "/api/v1/projects/{project}/issues/{issue}/fix-attempts", Gate::Fix),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}", Gate::Read),
    r("PATCH", "/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}", Gate::Fix),
    r("POST", "/api/v1/projects/{project}/fix-attempts/report", Gate::PipelineFix),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/causal-graph", Gate::Read),
    r("GET", "/api/v1/projects/{project}/events/{event_id}/causal-graph", Gate::Read),
    r("GET", "/api/v1/projects/{project}/releases/{release}/commits", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/suspect-commits", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/coverage", Gate::Read),
    r("GET", "/api/v1/projects/{project}/events/{event_id}/coverage", Gate::Read),
    r("GET", "/api/v1/projects/{project}/sessions/{session_id}/coverage", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/repro", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/repro/tests", Gate::Pipeline),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/repro/runs", Gate::Read),
    r("POST", "/api/v1/projects/{project}/issues/{issue}/repro/runs", Gate::PipelineFix),
    r("POST", "/api/v1/projects/{project}/issues/{issue}/repro/run-requests", Gate::Write),
    r("GET", "/api/v1/projects/{project}/repro/run-requests", Gate::PipelineFix),
    r("GET", "/api/v1/projects/{project}/sessions/{session_id}/repro", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/dependencies", Gate::Read),
    r("GET", "/api/v1/projects/{project}/dependencies", Gate::Read),
    r("GET", "/api/v1/projects/{project}/dependencies/{fingerprint}", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/symbolication", Gate::Read),
    r("GET", "/api/v1/projects/{project}/diagnose", Gate::Read),
    r("POST", "/api/v1/projects/{project}/canaries", Gate::Pipeline),
    r("GET", "/api/v1/projects/{project}/canaries/{id}", Gate::Pipeline),
    r("GET", "/api/v1/projects/{project}/releases/{release}/monitoring", Gate::Pipeline),
    r("GET", "/api/v1/projects/{project}/monitoring", Gate::Read),
    r("POST", "/api/v1/projects/{project}/artifact-sets/{set_id}/resolve-check", Gate::Pipeline),
    r("GET", "/api/v1/projects/{project}/events/{event_id}/symbolication", Gate::Read),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/flags", Gate::Read),
    r("GET", "/api/v1/projects/{project}/flows", Gate::Read),
    r("GET", "/api/v1/projects/{project}/flows/{name}", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/flows/{name}/settings", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/flow-impact", Gate::Read),
    r("GET", "/api/v1/projects/{project}/releases/{release}/flow-impact", Gate::Read),
    r("GET", "/api/v1/projects/{project}/outcomes", Gate::Read),
    r("GET", "/api/v1/projects/{project}/outcomes/{name}", Gate::Read),
    r("PUT", "/api/v1/projects/{project}/outcomes/{name}", Gate::Write),
    r("GET", "/api/v1/projects/{project}/issues/{issue}/outcome", Gate::Read),
    r("GET", "/api/v1/projects/{project}/mcp/connections", Gate::Read),
    r("DELETE", "/api/v1/projects/{project}/mcp/connections/{id}", Gate::Write),
    x("GET", "/.well-known/oauth-protected-resource", Gate::OAuth, "static metadata"),
    x("GET", "/.well-known/oauth-protected-resource/mcp", Gate::OAuth, "static metadata"),
    x("GET", "/.well-known/oauth-authorization-server", Gate::OAuth, "static metadata"),
    x(
        "POST",
        "/oauth/register",
        Gate::OAuth,
        "anonymous client registration, no tenant data; remote_mcp.rs (anonymous floods, per-address registration, eviction)",
    ),
    x("GET", "/oauth/authorize", Gate::OAuth, "renders a sign-in step, no tenant data; remote_mcp.rs"),
    x("GET", "/oauth/consent", Gate::OAuth, "lists only the signed-in user's projects; remote_mcp.rs"),
    x("POST", "/oauth/consent", Gate::OAuth, "grants only a project of the user's memberships; remote_mcp.rs"),
    x("POST", "/oauth/login", Gate::OAuth, "same credential check and limits as /auth/login"),
    x("POST", "/oauth/token", Gate::OAuth, "PKCE + client binding; remote_mcp.rs (code replay, refresh reuse)"),
    x("POST", "/oauth/revoke", Gate::OAuth, "revokes only the presenting client's token; remote_mcp.rs::cross-project revoke"),
    x("*", "/mcp", Gate::Mcp, "probed tool by tool below"),
];

/// Every `.route(…)` / `.route_service(…)` in `crates/server/src`, as (method, full path).
fn routes_in_source() -> BTreeSet<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../server/src");
    let mut found = BTreeSet::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            let source = std::fs::read_to_string(&path).unwrap();
            for line in source.lines() {
                for (needle, service) in [(".route(\"", false), (".route_service(\"", true)] {
                    let mut rest = line;
                    while let Some(at) = rest.find(needle) {
                        let after = &rest[at + needle.len()..];
                        let end = after.find('"').expect("route path ends");
                        let path = &after[..end];
                        let tail = &after[end..];
                        // The routers of these files and the `/v1/…` upload routes are mounted at the
                        // root; every other router is nested under `/api/v1`.
                        let full = if rel == "lib.rs" || rel == "mcp/oauth.rs" || rel == "mcp/mod.rs" || path.starts_with("/v1/") {
                            path.to_string()
                        } else {
                            format!("/api/v1{path}")
                        };
                        if service {
                            found.insert(("*".to_string(), full));
                        } else {
                            let next = tail.find(".route(").unwrap_or(tail.len());
                            let methods = methods_in(&tail[..next]);
                            assert!(!methods.is_empty(), "no method found for route {full} in {rel}: {line}");
                            for m in methods {
                                found.insert((m, full.clone()));
                            }
                        }
                        rest = &after[end..];
                    }
                }
            }
        }
    }
    found
}

fn methods_in(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in ["get", "post", "put", "patch", "delete", "options"] {
        let needle = format!("{m}(");
        let mut from = 0;
        while let Some(i) = s[from..].find(&needle) {
            let at = from + i;
            let before = s[..at].chars().last();
            if before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_') {
                out.push(m.to_ascii_uppercase());
            }
            from = at + needle.len();
        }
    }
    out
}

#[test]
fn every_route_in_the_source_is_in_the_inventory() {
    let source = routes_in_source();
    let listed: BTreeSet<(String, String)> = ROUTES.iter().map(|r| (r.method.to_string(), r.path.to_string())).collect();
    assert_eq!(listed.len(), ROUTES.len(), "a route is listed twice");
    let missing: Vec<_> = source.difference(&listed).collect();
    let stale: Vec<_> = listed.difference(&source).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "the isolation inventory and the server disagree.\n  served but not listed (add it to ROUTES with its gate, and to the probe): {missing:?}\n  listed but not served: {stale:?}"
    );
    for route in ROUTES {
        let exempt = matches!(route.gate, Gate::Public | Gate::Session | Gate::OAuth | Gate::Mcp | Gate::Ingest);
        assert_eq!(exempt, !route.note.is_empty(), "{} {}: a route outside the probe matrix needs a reason, and only those", route.method, route.path);
    }
    check_doc_section("routes", &routes_markdown());
}

fn routes_markdown() -> String {
    let mut out = String::from("| Method | Path | Credential | Isolation evidence |\n|---|---|---|---|\n");
    for route in ROUTES {
        let gate = match route.gate {
            Gate::Public => "none",
            Gate::Ingest => "ingest key",
            Gate::Upload => "upload / admin key (project from the key)",
            Gate::Read => "read / admin / fix key, dashboard session",
            Gate::Write => "admin key, dashboard writer + CSRF",
            Gate::Fix => "fix / admin key, dashboard writer + CSRF",
            Gate::Pipeline => "upload / read / admin / fix key, dashboard session",
            Gate::PipelineFix => "upload / fix / admin key, dashboard writer + CSRF",
            Gate::Session => "dashboard session",
            Gate::OAuth => "OAuth (public client + PKCE, dashboard sign-in)",
            Gate::Mcp => "MCP OAuth token / project-bound read key",
        };
        let evidence = if route.note.is_empty() { "probe matrix" } else { route.note };
        out.push_str(&format!("| {} | `{}` | {} | {} |\n", route.method, route.path, gate, evidence));
    }
    out
}

/// The generated inventory tables live in docs/security.md between markers. With
/// `ARGUS_WRITE_INVENTORY=1` the section is rewritten instead of compared.
fn check_doc_section(name: &str, body: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/security.md");
    let doc = std::fs::read_to_string(&path).unwrap_or_default();
    let (open, close) = (format!("<!-- inventory:{name} -->\n"), format!("<!-- /inventory:{name} -->"));
    let (Some(start), Some(end)) = (doc.find(&open), doc.find(&close)) else {
        panic!("docs/security.md has no {open:?} … {close:?} section");
    };
    let current = &doc[start + open.len()..end];
    if current == body {
        return;
    }
    if std::env::var("ARGUS_WRITE_INVENTORY").is_ok_and(|v| v == "1") {
        let updated = format!("{}{}{}", &doc[..start + open.len()], body, &doc[end..]);
        std::fs::write(&path, updated).unwrap();
        return;
    }
    panic!("docs/security.md section {name:?} is out of date; regenerate it with ARGUS_WRITE_INVENTORY=1 cargo test -p argus-e2e --test security_isolation");
}

// =============================================================================================
// Inventory: MCP tools
// =============================================================================================

/// Argument sets each tool is probed with. `every_mcp_tool_is_probed` keeps it equal to the tools
/// the server lists.
fn tool_args(tool: &str, ids: &Ids) -> Vec<Value> {
    let i = || json!({ "issue_id": ids.issue });
    match tool {
        "search_issues" => {
            vec![json!({ "query": ids.search }), json!({ "release": ids.release2 }), json!({ "priority": "urgent,high,medium,low", "order": "priority" })]
        }
        "get_issue" | "get_issue_triage" | "get_issue_handoff" | "get_dependency_context" | "get_suspect_commits" | "get_issue_flags" | "get_issue_impact" => {
            vec![i()]
        }
        "get_event" => vec![json!({ "event_id": ids.event })],
        "get_session_timeline" => vec![json!({ "session_id": ids.session })],
        "get_trace" => vec![json!({ "trace_id": ids.trace })],
        "compare_releases" => vec![json!({ "base": ids.release, "target": ids.release2 })],
        "get_release_regressions" => vec![json!({ "release": ids.release2 })],
        "get_release_monitoring" => vec![json!({}), json!({ "release": ids.release2 })],
        "get_noise_budget" => vec![json!({}), json!({ "days": 30 })],
        "get_fix_verification" => vec![i(), json!({})],
        "get_artifact_status" => vec![json!({ "artifact_set_id": ids.set_id })],
        "get_investigation_bundle" => vec![json!({ "issue_id": ids.issue, "max_bytes": 4000 }), json!({ "issue_id": ids.issue, "max_bytes": 200000 })],
        "get_causal_graph" | "get_symbolication_report" => vec![i(), json!({ "event_id": ids.event })],
        "get_coverage" => vec![i(), json!({ "event_id": ids.event }), json!({ "session_id": ids.session })],
        "get_repro_recipe" => vec![i(), json!({ "session_id": ids.session })],
        "list_flows" => vec![json!({}), json!({ "release": ids.release2 })],
        "diagnose_integration" => vec![json!({}), json!({ "event_id": ids.event }), json!({ "session_id": ids.session, "release": ids.release2 })],
        "get_flow_impact" => vec![json!({ "flow": ids.flow }), i(), json!({ "release": ids.release2 })],
        "list_outcomes" => vec![json!({}), json!({ "environment": "production" })],
        "get_outcome" => vec![json!({ "name": ids.flow }), i()],
        other => panic!("MCP tool {other} has no probe arguments: add it to tool_args"),
    }
}

#[test]
fn every_mcp_tool_is_probed() {
    let ids = Ids::random();
    let tools = argus_mcp::ArgusMcp::tools();
    assert!(tools.len() >= 23, "{} tools", tools.len());
    for tool in &tools {
        // Panics for a tool without probe arguments.
        let sets = tool_args(&tool.name, &ids);
        let properties = tool.input_schema.get("properties").and_then(Value::as_object).cloned().unwrap_or_default();
        assert!(properties.contains_key("project"), "{}: every tool takes `project`, which the probe sets to the victim's", tool.name);
        for args in sets {
            for key in args.as_object().unwrap().keys() {
                assert!(properties.contains_key(key), "{}: probe argument {key} is not in the schema", tool.name);
            }
        }
    }
}

// =============================================================================================
// Ids and probing
// =============================================================================================

#[derive(Clone, Debug)]
struct Ids {
    issue: String,
    event: String,
    session: String,
    trace: String,
    operation: String,
    release: String,
    release2: String,
    set_id: String,
    rule: String,
    slug: String,
    job: String,
    attempt: String,
    flow: String,
    sha: String,
    grant: String,
    subject: String,
    search: String,
    /// A dependency call's fingerprint (`dp1` + 32 letters a–p).
    dep: String,
    /// A canary (docs/adr/0038).
    canary: String,
}

fn hex(n: usize) -> String {
    let mut s = String::new();
    while s.len() < n {
        s.push_str(&Uuid::new_v4().simple().to_string());
    }
    s.truncate(n);
    s
}

impl Ids {
    fn random() -> Ids {
        let tag = hex(8);
        Ids {
            issue: Uuid::now_v7().to_string(),
            event: Uuid::now_v7().to_string(),
            session: Uuid::now_v7().to_string(),
            trace: hex(32),
            operation: Uuid::now_v7().to_string(),
            release: format!("rnd{tag}@1.0.0"),
            release2: format!("rnd{tag}@1.1.0"),
            set_id: format!("rnd-set-{tag}"),
            rule: Uuid::now_v7().to_string(),
            slug: format!("rnd-cron-{tag}"),
            job: format!("{}", 900_000_000 + (u32::from_str_radix(&tag[..6], 16).unwrap() % 99_000_000)),
            attempt: Uuid::now_v7().to_string(),
            flow: format!("rndflow{tag}"),
            sha: hex(64),
            grant: Uuid::now_v7().to_string(),
            subject: format!("rnd-subject-{tag}"),
            search: format!("rndsearch{tag}"),
            canary: Uuid::now_v7().to_string(),
            dep: format!("dp1{}", Uuid::new_v4().as_bytes().iter().flat_map(|b| [(b'a' + (b >> 4)) as char, (b'a' + (b & 15)) as char]).collect::<String>()),
        }
    }

    /// (value, placeholder) pairs, longest first so that no value is replaced inside another.
    fn substitutions(&self, project: &str) -> Vec<(String, String)> {
        let mut subs = vec![
            (self.issue.clone(), "<issue>"),
            (self.event.clone(), "<event>"),
            (self.session.clone(), "<session>"),
            (self.trace.clone(), "<trace>"),
            (self.operation.clone(), "<operation>"),
            (self.release.clone(), "<release>"),
            (self.release2.clone(), "<release2>"),
            (self.set_id.clone(), "<set>"),
            (self.rule.clone(), "<rule>"),
            (self.slug.clone(), "<slug>"),
            (self.attempt.clone(), "<attempt>"),
            (self.flow.clone(), "<flow>"),
            (self.sha.clone(), "<sha>"),
            (self.grant.clone(), "<grant>"),
            (self.subject.clone(), "<subject>"),
            (self.search.clone(), "<search>"),
            (self.dep.clone(), "<dep>"),
            (self.canary.clone(), "<canary>"),
            (project.to_string(), "<project>"),
        ]
        .into_iter()
        .filter(|(v, _)| v.len() >= 8)
        .map(|(v, p)| (v, p.to_string()))
        .collect::<Vec<_>>();
        subs.sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        subs
    }

    fn all(&self) -> Vec<&str> {
        vec![
            &self.issue,
            &self.event,
            &self.session,
            &self.trace,
            &self.operation,
            &self.release,
            &self.release2,
            &self.set_id,
            &self.rule,
            &self.slug,
            &self.attempt,
            &self.flow,
            &self.grant,
            &self.subject,
            &self.dep,
            &self.canary,
        ]
    }
}

fn fill(template: &str, project: &str, ids: &Ids) -> String {
    let id = if template.contains("/jobs/") {
        &ids.job
    } else if template.contains("/canaries/") {
        &ids.canary
    } else {
        &ids.grant
    };
    let mut path = template
        .replace("{project}", project)
        .replace("{issue}", &ids.issue)
        .replace("{event_id}", &ids.event)
        .replace("{session_id}", &ids.session)
        .replace("{trace_id}", &ids.trace)
        .replace("{operation_id}", &ids.operation)
        .replace("{release}", &ids.release2)
        .replace("{set_id}", &ids.set_id)
        .replace("{rule_id}", &ids.rule)
        .replace("{slug}", &ids.slug)
        .replace("{id}", id)
        .replace("{attempt}", &ids.attempt)
        .replace("{name}", &ids.flow)
        .replace("{sha256}", &ids.sha)
        .replace("{fingerprint}", &ids.dep)
        .replace("{suggestion}", &format!("digest_busy_rule:{}", ids.rule));
    if template.ends_with("/releases/compare") {
        path.push_str(&format!("?base={}&target={}", ids.release, ids.release2));
    }
    // The diagnosis looks an event up in the server's memory of recent ingest answers (shared by
    // every project) and in the database: the victim's event id must find nothing elsewhere.
    if template.ends_with("/diagnose") {
        path.push_str(&format!("?event_id={}&session_id={}&release={}", ids.event, ids.session, ids.release2));
    }
    path
}

/// Routes that create (or upsert) an object named by the request in the caller's own project.
fn creates(route: &Route) -> bool {
    matches!(
        (route.method, route.path),
        ("POST", "/v1/artifact-sets")
            | ("POST", "/v1/releases/{release}/commits")
            | ("POST", "/api/v1/projects/{project}/monitors")
            | ("POST", "/api/v1/projects/{project}/alert-rules")
            | ("POST", "/api/v1/projects/{project}/subjects/delete")
            | ("PUT", "/api/v1/projects/{project}/flows/{name}/settings")
            | ("PUT", "/api/v1/projects/{project}/outcomes/{name}")
            | ("POST", "/api/v1/projects/{project}/canaries")
    )
}

/// The body a route is called with: the same for victim and attacker, valid for the victim.
fn body_for(method: &str, template: &str, ids: &Ids) -> Option<Value> {
    let t = template;
    Some(match (method, t) {
        ("PATCH", _) if t.ends_with("/issues/{issue}") => json!({ "state": "acknowledged" }),
        ("POST", _) if t.ends_with("/subjects/delete") => json!({ "subject_id": ids.subject }),
        ("POST", _) if t.ends_with("/canaries") => json!({ "release": ids.release2 }),
        ("POST", _) if t.ends_with("/resolve-check") => json!({ "frames": [{ "kind": "js", "file": "/assets/app.min.js", "line": 1, "column": 1 }] }),
        ("POST", _) if t.ends_with("/alert-rules") => {
            json!({ "name": "probe rule", "trigger": "new_issue", "channel": "webhook", "webhook_url": "https://hooks.example.com/probe" })
        }
        ("PATCH", _) if t.ends_with("/alert-rules/{rule_id}") => json!({ "enabled": false }),
        ("POST", _) if t.ends_with("/monitors") => json!({ "slug": ids.slug, "schedule": { "every_seconds": 3600 } }),
        ("PUT", _) if t.ends_with("/settings/ingest") => json!({}),
        ("PUT", _) if t.ends_with("/settings/event-budget") => json!({ "period": "day", "max_events": 5_000_000 }),
        ("PUT", _) if t.ends_with("/mute") => json!({ "until_regression": true, "reason": "probe" }),
        ("PUT", _) if t.ends_with("/sampling") => json!({ "keep_per_hour": 50 }),
        ("PUT", _) if t.ends_with("/delivery") => json!({ "digest_minutes": 60, "quiet_hours": null }),
        ("PUT", _) if t.ends_with("/settings/triage") => json!({ "enabled": true, "monthly_budget_usd_cents": 100 }),
        ("PUT", _) if t.ends_with("/settings/grouping") => json!({ "version": 1, "reason": "probe" }),
        // The runner allow-list makes the victim's "run again" below a valid request (ROUTES puts this PUT before it).
        ("PUT", _) if t.ends_with("/settings/repro") => {
            json!({ "base_url": "http://127.0.0.1:5173", "actions": { "navigate:/": "" }, "runner": { "allowed_base_urls": ["http://127.0.0.1:5173"] } })
        }
        ("POST", _) if t.ends_with("/fix-attempts") => json!({ "pr_url": "https://github.com/acme/app/pull/9" }),
        ("POST", _) if t.ends_with("/repro/runs") => json!({ "result": "passed", "base_url": "http://127.0.0.1:5173" }),
        ("POST", _) if t.ends_with("/repro/run-requests") => json!({ "base_url": "http://127.0.0.1:5173" }),
        ("PATCH", _) if t.ends_with("/fix-attempts/{attempt}") => json!({ "state": "abandoned" }),
        ("POST", _) if t.ends_with("/fix-attempts/report") => json!({ "pr_url": "https://github.com/acme/app/pull/9", "state": "abandoned" }),
        ("PUT", _) if t.ends_with("/settings") => json!({ "timeout_seconds": null }),
        // The victim's expectation is declared by its SDK: a setting of it.
        ("PUT", _) if t.ends_with("/outcomes/{name}") => json!({ "critical": true, "store_keys": false }),
        ("POST", "/v1/artifact-sets") => json!({ "schema_version": 1, "artifact_set_id": ids.set_id, "platform": "web",
                                                  "files": [{ "kind": "js_bundle", "name": "probe.js", "sha256": ids.sha, "size": 3 }] }),
        ("POST", "/v1/releases/{release}/commits") => commits_body("probe", "probe commit"),
        ("PUT", _) => json!({}),
        _ => return None,
    })
}

#[derive(Clone)]
enum Cred {
    Key(String),
    User { cookie: String, csrf: String },
}

async fn send(h: &Harness, cred: &Cred, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let mut req = h.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), h.url(path));
    req = match cred {
        Cred::Key(k) => req.bearer_auth(k),
        Cred::User { cookie, csrf } => req.header("cookie", cookie).header("x-argus-csrf", csrf),
    };
    if let Some(b) = body {
        req = req.json(b);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// `path → leaf` of a JSON value; arrays also record their length.
fn flatten(v: &Value, path: String, out: &mut BTreeMap<String, Value>) {
    match v {
        Value::Object(o) => {
            if o.is_empty() {
                out.insert(path.clone(), json!({}));
            }
            for (k, v) in o {
                flatten(v, format!("{path}/{k}"), out);
            }
        }
        Value::Array(a) => {
            out.insert(format!("{path}/#"), json!(a.len()));
            for (i, v) in a.iter().enumerate() {
                flatten(v, format!("{path}/{i}"), out);
            }
        }
        other => {
            out.insert(path, other.clone());
        }
    }
}

fn normalized(status: u16, body: &Value, subs: &[(String, String)]) -> BTreeMap<String, Value> {
    let mut text = body.to_string();
    for (value, placeholder) in subs {
        text = text.replace(value.as_str(), placeholder);
    }
    let mut out = BTreeMap::new();
    flatten(&serde_json::from_str(&text).unwrap_or(Value::String(text)), String::new(), &mut out);
    out.insert("/#status".into(), json!(status));
    out
}

fn differing(a: &BTreeMap<String, Value>, b: &BTreeMap<String, Value>) -> BTreeSet<String> {
    a.keys().chain(b.keys()).filter(|k| a.get(*k) != b.get(*k)).cloned().collect()
}

/// Parents of differing array lengths cover everything below them.
fn covered(volatile: &BTreeSet<String>, key: &str) -> bool {
    volatile.contains(key) || volatile.iter().any(|v| v.ends_with("/#") && key.starts_with(&v[..v.len() - 1]))
}

/// What the victim owns that an attacker must never see unless it named it itself.
struct Secrets {
    ids: Ids,
    project_id: String,
}

impl Secrets {
    fn leaked_in(&self, request: &str, body: &Value) -> Vec<String> {
        let text = body.to_string();
        let mut leaked = Vec::new();
        if text.contains(MARK) {
            leaked.push(MARK.to_string());
        }
        for value in self.ids.all().into_iter().chain([self.project_id.as_str()]) {
            if !request.contains(value) && text.contains(value) {
                leaked.push(value.to_string());
            }
        }
        leaked
    }
}

/// Calls `request(ids)` with random ids, the victim's ids and random ids again, and asserts that
/// the victim's answer is the random one and carries nothing of the victim.
///
/// `repeat`: another credential of the same attacker project already made this request, so an
/// idempotent create answers "exists" (200) where a fresh one answers "created" (201). The first
/// credential of each project is compared strictly: that is where a shared namespace would show.
async fn probe<F, Fut>(label: &str, secrets: &Secrets, project: (&str, &str), repeat: bool, request: F) -> u16
where
    F: Fn(Ids, String) -> Fut,
    Fut: std::future::Future<Output = (String, u16, Value)>,
{
    let (victim_project, random_project) = project;
    let r1 = Ids::random();
    let r2 = Ids::random();
    let (_, s1, b1) = request(r1.clone(), random_project.to_string()).await;
    let (req, sv, bv) = request(secrets.ids.clone(), victim_project.to_string()).await;
    let (_, s2, b2) = request(r2.clone(), random_project.to_string()).await;
    let leaked = secrets.leaked_in(&req, &bv);
    assert!(leaked.is_empty(), "{label}: {req} answered {sv} with the victim's {leaked:?}: {bv}");
    if repeat {
        // The answer describes the caller's own earlier create; only its class is comparable.
        assert_eq!(sv / 100, s1 / 100, "{label}: {req} answered {sv}, random ids {s1}");
        return sv;
    }
    let n1 = normalized(s1, &b1, &r1.substitutions(random_project));
    let n2 = normalized(s2, &b2, &r2.substitutions(random_project));
    let nv = normalized(sv, &bv, &secrets.ids.substitutions(victim_project));
    let volatile = differing(&n1, &n2);
    let tells: Vec<String> = differing(&n1, &nv).into_iter().filter(|k| !covered(&volatile, k)).collect();
    assert!(tells.is_empty(), "{label}: {req} answers the victim's ids differently from random ones at {tells:?}\n victim: {sv} {bv}\n random: {s1} {b1}");
    sv
}

// =============================================================================================
// The scenario
// =============================================================================================

struct Attacker {
    label: String,
    cred: Cred,
    /// Project references the attacker tries: its own, and the victim's slug and id.
    projects: Vec<String>,
}

fn web(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "web" })
}

fn commits_body(label: &str, subject: &str) -> Value {
    let sha = |l: &str| format!("{:0<40}", l.bytes().map(|b| format!("{b:02x}")).collect::<String>());
    json!({ "schema_version": 1, "head_sha": sha(&format!("{label}h")), "base_sha": sha(&format!("{label}b")), "platform": "web", "environment": "production",
            "path_prefix": "", "identity": "name", "range": { "complete": true },
            "commits": [{ "sha": sha(&format!("{label}h")), "parents": [sha(&format!("{label}b"))], "author": { "name": "Dev", "email": "dev@example.com" },
                          "committed_at": "2026-11-13T10:00:00Z", "subject": subject,
                          "files": [{ "path": "src/checkout.ts", "change": "modified", "hunks": [[10, 4, 10, 3]] }] }] })
}

/// The events of one failing checkout: a session, a flow run that fails, a traced request with a
/// failing query, and the error — with ids the caller chooses, so an attacker can reuse them.
fn checkout_events(ids: &Ids, event_id: &str, text: &str) -> Vec<Value> {
    let (s, t, op) = (&ids.session, &ids.trace, &ids.operation);
    let at = now_iso();
    vec![
        json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": at, "session_id": s, "subject_id": ids.subject,
                "flags": { "checkout_v9": "on" } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "page_view", "occurred_at": at, "session_id": s,
                "attributes": { "route": "/checkout" } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": format!("{}.started", ids.flow), "occurred_at": at, "operation_id": op, "session_id": s,
                "subject_id": ids.subject, "attributes": { "critical": true } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/checkout", "occurred_at": at, "trace_id": t, "span_id": "a1a1a1a1a1a1a1a1",
                "duration_ms": 5100, "outcome": "error", "span": { "kind": "server", "status": "error" }, "session_id": s }),
        json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "postgresql SELECT carts", "occurred_at": at, "trace_id": t, "span_id": "b2b2b2b2b2b2b2b2",
                "parent_span_id": "a1a1a1a1a1a1a1a1", "duration_ms": 5003, "outcome": "timeout", "error_code": "57014", "level": "warning",
                "span": { "kind": "client", "status": "error" },
                "attributes": { "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["carts"], "db.statement_shape": "SELECT … FROM \"carts\" WHERE \"carts\".\"id\" = ?" } }),
        json!({ "event_id": event_id, "kind": "error", "occurred_at": at, "session_id": s, "subject_id": ids.subject, "trace_id": t,
                "span_id": "c3c3c3c3c3c3c3c3", "parent_span_id": "a1a1a1a1a1a1a1a1", "operation_id": op, "artifact_set_id": ids.set_id, "error_code": "CART_TIMEOUT",
                "flags": { "checkout_v9": "on" },
                "attributes": { "route": "/checkout", "note": text },
                "exception": { "handled": false, "values": [{ "type": "CheckoutError", "message": format!("checkout failed {} {text}", ids.search),
                    "stack": { "format": "js", "frames": [{ "function": "submitCart", "file": "app:///src/checkout.ts", "line": 11, "column": 3 }] } }] } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": format!("{}.failed", ids.flow), "occurred_at": at, "operation_id": op, "session_id": s,
                "subject_id": ids.subject, "duration_ms": 5200, "outcome": "error", "error_code": "CART_TIMEOUT", "attributes": { "critical": true } }),
        // An outcome expectation of the checkout (docs/adr/0039): instances and buckets. Its
        // deadline is a week away: an unmet one would open an issue and fire the victim's rule.
        json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "argus.outcome", "occurred_at": at, "trace_id": t, "subject_id": ids.subject,
                "attributes": { "outcome": ids.flow, "outcome_event": "expect", "key": ids.operation, "within_ms": 604_800_000_i64, "show_key": true } }),
    ]
}

async fn login(h: &Harness, t: &Tenant, email: &str) -> Cred {
    let hash = argus_server::session::hash_password("correct horse battery").unwrap();
    h.db.create_user(t.tenant_id, email, &hash, "owner").await.unwrap();
    let res = h.http.post(h.url("/api/v1/auth/login")).json(&json!({ "email": email, "password": "correct horse battery" })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let body: Value = res.json().await.unwrap();
    Cred::User { cookie, csrf: body["csrf_token"].as_str().unwrap().to_string() }
}

/// An OAuth MCP connection of `user` to `project`, issued directly through the store (the browser
/// flow itself is remote_mcp.rs's subject). Returns (grant id, access token).
async fn grant(h: &Harness, tenant: Uuid, project: Uuid, email: &str) -> (Uuid, String) {
    let user = h.db.find_user_by_email(email).await.unwrap().unwrap().0;
    let access = format!("argus_mt_{}", hex(48));
    let refresh = format!("argus_mr_{}", hex(48));
    let now = chrono::Utc::now();
    let resource = h.url("/mcp");
    let id =
        h.db.create_mcp_grant(
            &argus_storage_postgres::mcp::NewGrant {
                tenant_id: tenant,
                project_id: project,
                user_id: user,
                client_id: "probe-client",
                client_name: "probe client",
                redirect_uri: "http://127.0.0.1/cb",
                scope: "argus:read",
                resource: &resource,
            },
            &argus_storage_postgres::mcp::IssuedTokens {
                access_token: &access,
                access_expires_at: now + chrono::Duration::hours(1),
                refresh_token: &refresh,
                refresh_expires_at: now + chrono::Duration::days(1),
            },
        )
        .await
        .unwrap();
    (id, access)
}

async fn key(h: &Harness, tenant: Uuid, project: Uuid, kind: KeyKind) -> String {
    h.db.create_api_key(tenant, Some(project), kind, "probe").await.unwrap()
}

async fn drain_all(h: &Harness) {
    for _ in 0..20 {
        if h.drain().await == Default::default() {
            return;
        }
    }
}

/// Runs the worker until no project job is queued or running, waiting for jobs scheduled a
/// little ahead (retry backoff, debounced evaluations) instead of guessing with a sleep. The
/// tenant-wide monitor evaluator (no project) re-queues itself forever and is not waited for; the
/// only monitor here is due an hour after it was created, so its evaluation changes nothing.
async fn quiesce(h: &Harness) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        drain_all(h).await;
        let pending: Vec<(String, f64)> = sqlx::query(
            "SELECT kind, GREATEST(extract(epoch FROM run_at - now()), 0)::float8 FROM jobs
             WHERE project_id IS NOT NULL AND state IN ('queued', 'running') ORDER BY run_at",
        )
        .fetch_all(h.db.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        let Some((_, wait)) = pending.first() else { return };
        assert!(std::time::Instant::now() < deadline, "project jobs still pending after 120 s: {pending:?}");
        tokio::time::sleep(std::time::Duration::from_secs_f64(wait.clamp(0.05, 5.0))).await;
    }
}

/// Several victim views are anchored to the current UTC hour or day, not to the data:
/// `stats/errors` (hourly buckets of the last 24 h, ending at this hour), `flows/{name}` (series
/// points at whole hours), `releases/{release}/flow-impact` (observation / recent / previous-release
/// windows floored to the hour, adoption by UTC day; no window parameter). Across an hour boundary
/// every bucket shifts and the recent window moves past the victim's own runs, so a before / after
/// comparison of those views says nothing about isolation. Both snapshots therefore lie in one UTC
/// hour: the baseline is taken only with `HOUR_MARGIN_SECS` left in the hour (else after the next
/// boundary), and the comparison refuses to run when the phase took longer than that.
const HOUR_MARGIN_SECS: i64 = 300;

fn utc_hour(at: chrono::DateTime<chrono::Utc>) -> i64 {
    at.timestamp().div_euclid(3600)
}

async fn room_in_this_hour() {
    // Reproduction hook: `ARGUS_ISOLATION_HOUR_GUARD=off` skips the wait.
    if std::env::var("ARGUS_ISOLATION_HOUR_GUARD").is_ok_and(|v| v == "off") {
        return;
    }
    let left = 3600 - chrono::Utc::now().timestamp().rem_euclid(3600);
    if left < HOUR_MARGIN_SECS {
        tokio::time::sleep(std::time::Duration::from_secs(left as u64 + 2)).await;
    }
}

/// Every GET the victim can make, answered for the victim: what the attackers must not change.
async fn victim_view(h: &Harness, victim: &Cred, upload: &Cred, ids: &Ids) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for route in ROUTES.iter().filter(|r| r.method == "GET") {
        let cred = match route.gate {
            Gate::Read | Gate::Write | Gate::Fix | Gate::Pipeline | Gate::PipelineFix => victim,
            Gate::Upload => upload,
            _ => continue,
        };
        let path = fill(route.path, "app", ids);
        let (status, body) = send(h, cred, "GET", &path, None).await;
        out.insert(route.path.to_string(), normalized(status, &body, &[]));
    }
    out
}

async fn isolation_scenario(plain_owner: bool) {
    // Bulk traffic would trip the per-project rate limit, which is not under test here; triage
    // runs against the scripted fake provider, so its prompts and stored hypotheses exist.
    let provider = FakeProvider::grounded();
    let h = Harness::start_options(Options {
        config: ServerConfig {
            ingest_rate_per_sec: 1e6,
            ingest_burst: 1e6,
            triage: Availability { provider_configured: true, prices: PriceTable::default() },
            ..Default::default()
        },
        worker: WorkerConfig { triage: Some(TriageRuntime::new(provider.clone(), PriceTable::default())), ..Default::default() },
        remote_mcp: true,
        schema_owner_not_superuser: plain_owner,
    })
    .await;
    if plain_owner {
        let (superuser, bypass): (bool, bool) = sqlx::query("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = $1")
            .bind(&h.schema_owner)
            .fetch_one(h.db.pool())
            .await
            .map(|r| (r.get(0), r.get(1)))
            .unwrap();
        assert_eq!((superuser, bypass), (false, false), "the schema owner of this run must be a plain role");
    }

    // ---- the victim: project `app` of tenant A, with data on every surface ---------------------
    let a = &h.a;
    let a_admin = Cred::Key(a.admin_key.clone());
    let a_upload = Cred::Key(a.upload_key.clone());
    let victim_email = "victim-owner@example.com";
    let _victim_user = login(&h, a, victim_email).await;
    let (status, body) =
        send(&h, &a_admin, "PUT", "/api/v1/projects/app/settings/triage", Some(&json!({ "enabled": true, "monthly_budget_usd_cents": 500 }))).await;
    assert_eq!(status, 200, "{body}");
    // A grouping version history of the victim (docs/adr/0035): to v1 and back to the default v2.
    for version in [1, 2] {
        let (status, body) =
            send(&h, &a_admin, "PUT", "/api/v1/projects/app/settings/grouping", Some(&json!({ "version": version, "reason": "victim history" }))).await;
        assert_eq!(status, 200, "{body}");
    }

    let mut ids = Ids::random();
    ids.release = "vz9q-web@1.0.0".into();
    ids.release2 = "vz9q-web@1.1.0".into();
    ids.set_id = "vz9q-set".into();
    ids.slug = "vz9q-cron".into();
    ids.flow = "checkoutvz9q".into();
    ids.subject = "vz9q-subject".into();
    ids.search = "vz9qsearch".into();
    ids.trace = "4bf92f3577b34da6a3ce929d0e0e47aa".into();
    // The probe manifest's file: the victim's upload reaches the hash check.
    ids.sha = "b".repeat(64);
    let victim_text = format!("{MARK} customer note");
    // A baseline release without the error, then the failing one.
    let baseline: Vec<Value> = (0..3)
        .map(|_| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": Uuid::now_v7() }))
        .collect();
    h.ingest(baseline, web(&ids.release)).await;
    h.ingest(checkout_events(&ids, &ids.event, &victim_text), web(&ids.release2)).await;
    // The SDK's call statistics of the failing query (no fingerprint is sent with the span: the
    // server derives it from system, operation and table): its 5-minute window, its baseline and
    // its inspection view.
    ids.dep = argus_server::dependencies::model::fingerprint_of(&["postgresql", "SELECT", "carts"]);
    let mut b = vec![0; 16];
    b[12] = 40;
    h.ingest(
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "argus.dependency.stats", "level": "info", "occurred_at": now_iso(),
                     "attributes": { "interval_ms": 60000, "entries": [{ "f": ids.dep, "s": "postgresql", "n": 40, "e": 12, "b": b }] } })],
        web(&ids.release2),
    )
    .await;
    // What the ingest diagnosis keeps of the victim: a retried batch (its events answered
    // `duplicate`, held in the server's recent-answer memory) and a revoked ingest key the app
    // still sends (counted in `ingest_rejections` for the key's own project).
    h.ingest(checkout_events(&ids, &ids.event, &victim_text)[5..6].to_vec(), web(&ids.release2)).await;
    let revoked = h.db.issue_api_key(a.tenant_id, a.project_id, KeyKind::Ingest, "old build", None, "operator:cli").await.unwrap();
    h.db.revoke_api_key_as(a.tenant_id, &revoked[..17], "operator:cli").await.unwrap();
    assert_eq!(h.ingest_as(&revoked, vec![], json!({})).await.0, 401);
    let (status, body) =
        send(&h, &a_upload, "POST", &format!("/v1/releases/{}/commits", ids.release2), Some(&commits_body("victim", &format!("{MARK} change")))).await;
    assert!(status == 200 || status == 201, "{body}");
    let (status, body) = send(&h, &a_upload, "POST", "/v1/artifact-sets", body_for("POST", "/v1/artifact-sets", &ids).as_ref()).await;
    assert_eq!(status, 201, "{body}");
    // A canary of the failing release and its arrival (docs/adr/0038): canaries, canary_arrivals,
    // and through the worker the release's monitoring check.
    let (status, body) = send(&h, &a_admin, "POST", "/api/v1/projects/app/canaries", Some(&json!({ "release": ids.release2 }))).await;
    assert_eq!(status, 201, "{body}");
    let token = body["data"]["token"].as_str().unwrap().to_string();
    ids.canary = body["data"]["id"].as_str().unwrap().to_string();
    h.ingest(
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
                     "exception": { "values": [{ "type": "Error", "message": format!("Argus verification error {token}") }] } })],
        web(&ids.release2),
    )
    .await;
    // A verified native artifact (R8 mapping): the bytes a "reuse what is already stored" rule
    // could hand to another project that merely names their hash.
    let mapping = std::fs::read(argus_e2e::fixtures().join("android/mapping.txt")).unwrap();
    let native = |set: &str| {
        json!({ "schema_version": 1, "artifact_set_id": set, "platform": "android",
                "files": [{ "kind": "proguard", "name": "mapping.txt", "sha256": argus_e2e::sha256(&mapping), "size": mapping.len() }] })
    };
    h.upload_set(a, native("vz9q-android-1"), &[("mapping.txt", mapping.clone())]).await;
    // Positive control: the victim's own next build reuses it without sending the bytes.
    let (status, body) = send(&h, &a_upload, "POST", "/v1/artifact-sets", Some(&native("vz9q-android-2"))).await;
    assert_eq!((status, body["files"][0]["state"].as_str()), (201, Some("uploaded")), "{body}");
    drain_all(&h).await;
    let event = h.event(&ids.event).await;
    ids.issue = event["issue_id"].as_str().unwrap_or_else(|| panic!("no issue: {event}")).to_string();

    let (status, body) = send(
        &h,
        &a_admin,
        "POST",
        "/api/v1/projects/app/alert-rules",
        Some(&json!({ "name": format!("{MARK} rule"), "trigger": "new_issue", "channel": "webhook", "webhook_url": "https://hooks.example.com/vz9q" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    ids.rule = body["data"]["id"].as_str().unwrap().to_string();
    // The noise controls of the victim (docs/adr/0041): a mute with a reason, a sampled issue, a
    // digest rule, an event budget — and their history rows.
    for (path, body) in [
        (format!("/api/v1/projects/app/issues/{}/mute", ids.issue), json!({ "until_regression": true, "reason": format!("{MARK} noisy") })),
        (format!("/api/v1/projects/app/issues/{}/sampling", ids.issue), json!({ "keep_per_hour": 100 })),
        (format!("/api/v1/projects/app/alert-rules/{}/delivery", ids.rule), json!({ "digest_minutes": 30 })),
        ("/api/v1/projects/app/settings/event-budget".to_string(), json!({ "period": "month", "max_events": 50_000_000 })),
    ] {
        let (status, res) = send(&h, &a_admin, "PUT", &path, Some(&body)).await;
        assert_eq!(status, 200, "{path}: {res}");
    }
    let (status, body) =
        send(&h, &a_admin, "POST", "/api/v1/projects/app/monitors", Some(&json!({ "slug": ids.slug, "schedule": { "every_seconds": 3600 } }))).await;
    assert!(status == 200 || status == 201, "{body}");
    let (status, body) = send(
        &h,
        &a_admin,
        "POST",
        &format!("/api/v1/projects/app/issues/{}/fix-attempts", ids.issue),
        Some(&json!({ "pr_url": "https://github.com/acme/app/pull/77", "summary": format!("{MARK} fix") })),
    )
    .await;
    assert!(status == 200 || status == 201, "{body}");
    ids.attempt = body["data"]["id"].as_str().unwrap().to_string();
    let (grant_id, _victim_token) = grant(&h, a.tenant_id, a.project_id, victim_email).await;
    ids.grant = grant_id.to_string();
    // A dead-lettered job of the victim's project (the queue has no RLS: ADR 0004).
    let job: i64 = sqlx::query(
        "INSERT INTO jobs (tenant_id, project_id, kind, payload, state, attempts, dead_at, last_error) VALUES ($1, $2, 'reprocess_artifacts', '{}', 'dead', 8, now(), $3) RETURNING id",
    )
    .bind(a.tenant_id)
    .bind(a.project_id)
    .bind(format!("{MARK} failure"))
    .fetch_one(h.db.pool())
    .await
    .unwrap()
    .get(0);
    ids.job = job.to_string();
    quiesce(&h).await;

    let secrets = Secrets { ids: ids.clone(), project_id: a.project_id.to_string() };
    room_in_this_hour().await;
    let baseline_at = chrono::Utc::now();
    let before = victim_view(&h, &a_admin, &a_upload, &ids).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let before2 = victim_view(&h, &a_admin, &a_upload, &ids).await;
    // Reproduction hook: `ARGUS_ISOLATION_HOLD_UNTIL=<unix seconds>` stretches the attack phase
    // to that moment (e.g. across an hour boundary), as a slow, loaded machine would.
    if let Some(until) = std::env::var("ARGUS_ISOLATION_HOLD_UNTIL").ok().and_then(|v| v.parse::<i64>().ok()) {
        let wait = until - chrono::Utc::now().timestamp();
        if wait > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(wait as u64)).await;
        }
    }

    // ---- the attackers ----------------------------------------------------------------------
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    let other = h.db.create_project(a.tenant_id, "other", "other").await.unwrap();
    let o = Tenant {
        tenant_id: a.tenant_id,
        project_id: other.id,
        slug: "other".into(),
        ingest_key: key(&h, a.tenant_id, other.id, KeyKind::Ingest).await,
        upload_key: key(&h, a.tenant_id, other.id, KeyKind::Upload).await,
        read_key: key(&h, a.tenant_id, other.id, KeyKind::Read).await,
        admin_key: key(&h, a.tenant_id, other.id, KeyKind::Admin).await,
    };
    let b_user = login(&h, &b, "b-owner@example.com").await;
    let victim_id = a.project_id.to_string();
    let mut attackers = Vec::new();
    for (name, t, own) in [("B", &b, "app"), ("A/other", &o, "other")] {
        let mut projects = vec![own.to_string(), victim_id.clone()];
        if own != "app" {
            projects.push("app".into());
        }
        for (kind, cred) in [
            ("read", t.read_key.clone()),
            ("admin", t.admin_key.clone()),
            ("fix", key(&h, t.tenant_id, t.project_id, KeyKind::Fix).await),
            ("upload", t.upload_key.clone()),
            ("ingest", t.ingest_key.clone()),
        ] {
            attackers.push(Attacker { label: format!("{name} {kind} key"), cred: Cred::Key(cred), projects: projects.clone() });
        }
    }
    attackers.push(Attacker { label: "B dashboard owner".into(), cred: b_user.clone(), projects: vec!["app".into(), victim_id.clone()] });

    // ---- 0. a file hash the victim's project stored does not let another project claim it ----
    for t in [&b, &o] {
        let (status, body) = send(&h, &Cred::Key(t.upload_key.clone()), "POST", "/v1/artifact-sets", Some(&native("vz9q-android-2"))).await;
        assert_eq!((status, body["files"][0]["state"].as_str()), (201, Some("missing")), "{} reused the victim's bytes: {body}", t.slug);
        let (status, body) = send(&h, &Cred::Key(t.upload_key.clone()), "POST", "/v1/artifact-sets/vz9q-android-2/finalize", None).await;
        assert_eq!(status, 409, "a set naming only the victim's hash became ready in {}: {body}", t.slug);
    }

    // ---- 1. every MCP tool, as attacker read keys and attacker OAuth connections ---------------
    let o_email = "a-other-user@example.com";
    let _ = login(&h, &o, o_email).await;
    let mut tool_calls = 0usize;
    for tool in argus_mcp::ArgusMcp::tools() {
        for (n, args) in tool_args(&tool.name, &ids).into_iter().enumerate() {
            // The victim's own read key answers: the probe is not vacuous.
            let answer = mcp_call(&h, &key(&h, a.tenant_id, a.project_id, KeyKind::Read).await, &tool.name, &args).await;
            assert!(answer.get("error").is_none(), "victim's own {} {args} failed: {answer}", tool.name);
            for who in ["B read key", "A/other read key", "B OAuth token", "A/other OAuth token"] {
                for project in [None, Some("app"), Some(victim_id.as_str())] {
                    // One credential per probe: the endpoint's per-credential rate limit is not under test.
                    let credential = match who {
                        "B OAuth token" => grant(&h, b.tenant_id, b.project_id, "b-owner@example.com").await.1,
                        "A/other OAuth token" => grant(&h, a.tenant_id, o.project_id, o_email).await.1,
                        "B read key" => key(&h, b.tenant_id, b.project_id, KeyKind::Read).await,
                        _ => key(&h, a.tenant_id, o.project_id, KeyKind::Read).await,
                    };
                    let label = format!("MCP {} #{n} as {who} with project {project:?}", tool.name);
                    let h = &h;
                    let (tool, args, credential) = (tool.name.to_string(), args.clone(), credential.clone());
                    let random_project = match project {
                        Some(p) if p == victim_id => Some(Uuid::now_v7().to_string()),
                        other => other.map(str::to_string),
                    };
                    probe(&label, &secrets, (project.unwrap_or("-"), random_project.as_deref().unwrap_or("-")), false, move |ids: Ids, project: String| {
                        let (tool, args, credential) = (tool.clone(), args.clone(), credential.clone());
                        async move {
                            let mut args = rebind(&args, &ids);
                            if project != "-" {
                                args["project"] = json!(project);
                            }
                            let answer = mcp_call(h, &credential, &tool, &args).await;
                            (format!("{tool} {args}"), 200, answer)
                        }
                    })
                    .await;
                    tool_calls += 1;
                }
            }
        }
    }
    assert!(tool_calls >= 23 * 12, "{tool_calls} tool calls");

    // ---- 2. every route × every attacker × every project reference ----------------------------
    // Reads first: an attacker's own writes below may reuse the victim's names in its own project
    // (a monitor slug, a flow name), which a later read of that project would then rightly show.
    let mut probes = 0usize;
    let mut done = BTreeSet::new();
    // Creates go last: after an attacker created an object under the victim's name in its own
    // project (a set id, a slug), later probes of that name rightly find the attacker's object.
    for pass in ["read", "list", "write", "create"] {
        if pass == "list" {
            list_probes(&h, &attackers, &secrets).await;
            continue;
        }
        for route in ROUTES {
            let wanted = match pass {
                "read" => route.method == "GET",
                "write" => route.method != "GET" && !creates(route),
                _ => creates(route),
            };
            if !matches!(route.gate, Gate::Read | Gate::Write | Gate::Fix | Gate::Pipeline | Gate::PipelineFix | Gate::Upload) || !wanted {
                continue;
            }
            for attacker in &attackers {
                let projects: Vec<String> = if route.gate == Gate::Upload { vec!["-".into()] } else { attacker.projects.clone() };
                for project in &projects {
                    let random_project = if project == &victim_id || project == "app" && attacker.label.starts_with("A/") {
                        Uuid::now_v7().to_string()
                    } else {
                        project.clone()
                    };
                    let label = format!("{} {} as {} in {project}", route.method, route.path, attacker.label);
                    let owner = attacker.label.split(' ').next().unwrap_or_default().to_string();
                    let repeat = !done.insert((owner, route.method, route.path, project.clone()));
                    let h = &h;
                    let cred = attacker.cred.clone();
                    probe(&label, &secrets, (project.as_str(), random_project.as_str()), repeat, move |ids: Ids, project: String| {
                        let cred = cred.clone();
                        async move {
                            let path = fill(route.path, &project, &ids);
                            let body = body_for(route.method, route.path, &ids);
                            let (status, answer) = send(h, &cred, route.method, &path, body.as_ref()).await;
                            (format!("{path} {}", body.map(|b| b.to_string()).unwrap_or_default()), status, answer)
                        }
                    })
                    .await;
                    probes += 1;
                }
            }
        }
    }
    assert!(probes > 500, "{probes} probes");

    // ---- 3. the worker: attacker events reuse every id and name of the victim's -----------------
    for t in [&b, &o] {
        let (status, body) = send(
            &h,
            &Cred::Key(t.admin_key.clone()),
            "PUT",
            &format!("/api/v1/projects/{}/settings/triage", t.slug),
            Some(&json!({ "enabled": true, "monthly_budget_usd_cents": 500 })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let (status, body) = h.ingest_as(&t.ingest_key, checkout_events(&ids, &ids.event, "attacker note"), web(&ids.release2)).await;
        assert_eq!(status, 200, "{body}");
        // The probe matrix deleted the subject in the attacker's own project already, so the
        // events that name it are refused there; the rest is stored.
        let results = body["results"].as_array().unwrap();
        assert!(results.iter().all(|r| r["status"] == "accepted" || r["reason"] == "subject_deleted"), "{body}");
        assert!(results.iter().any(|r| r["status"] == "accepted"), "{body}");
        // Refused credentials of the attacker's own project (revoked ingest key, a read key sent to
        // ingest), the victim's event ids answered `duplicate` there, and a request marked as a
        // doctor probe: the diagnosis counts each for the credential's own project only.
        let revoked = h.db.issue_api_key(t.tenant_id, t.project_id, KeyKind::Ingest, "old", None, "operator:cli").await.unwrap();
        h.db.revoke_api_key_as(t.tenant_id, &revoked[..17], "operator:cli").await.unwrap();
        for refused in [&revoked, &t.read_key] {
            let res = h.http.post(h.url("/v1/events")).bearer_auth(refused).json(&json!({ "schema_version": 1, "events": [] })).send().await.unwrap();
            assert!(res.status() == 401 || res.status() == 403);
        }
        let probe = h
            .http
            .post(h.url("/v1/events"))
            .bearer_auth(&revoked)
            .header("x-argus-probe", "1")
            .json(&json!({ "schema_version": 1, "events": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(probe.status(), 401);
        let (status, _) = h.ingest_as(&t.ingest_key, checkout_events(&ids, &ids.event, "attacker note")[5..6].to_vec(), web(&ids.release2)).await;
        assert_eq!(status, 200);
        let (status, body) = h.ingest_as(&t.ingest_key, checkout_events(&ids, &Uuid::now_v7().to_string(), "attacker note"), web(&ids.release)).await;
        assert_eq!(status, 200, "{body}");
        // The probe matrix already gave this release a commit set in the attacker's project; a
        // different one may be refused, which is fine: either way nothing of the victim's moves.
        let (status, body) = send(
            &h,
            &Cred::Key(t.upload_key.clone()),
            "POST",
            &format!("/v1/releases/{}/commits", ids.release2),
            Some(&commits_body("attacker", "attacker change")),
        )
        .await;
        assert!(status < 500, "{body}");
        let (status, _) = send(&h, &Cred::Key(t.upload_key.clone()), "POST", "/v1/artifact-sets", body_for("POST", "/v1/artifact-sets", &ids).as_ref()).await;
        assert!(status == 200 || status == 201);
        let (status, body) = send(
            &h,
            &Cred::Key(t.admin_key.clone()),
            "POST",
            &format!("/api/v1/projects/{}/subjects/delete", t.slug),
            Some(&json!({ "subject_id": ids.subject })),
        )
        .await;
        assert_eq!(status, 200, "{body}");
    }
    quiesce(&h).await;
    let after = victim_view(&h, &a_admin, &a_upload, &ids).await;
    let after_at = chrono::Utc::now();
    let guard_off = std::env::var("ARGUS_ISOLATION_HOUR_GUARD").is_ok_and(|v| v == "off");
    assert!(
        guard_off || utc_hour(baseline_at) == utc_hour(after_at),
        "the victim's snapshots straddle a UTC hour boundary ({baseline_at} → {after_at}, longer than the {HOUR_MARGIN_SECS} s margin): hour-anchored views cannot be compared; this is not an isolation result"
    );
    if let Ok(dir) = std::env::var("ARGUS_ISOLATION_DUMP") {
        let dump = json!({ "before": before, "before2": before2, "after": after });
        std::fs::write(Path::new(&dir).join(format!("views-{plain_owner}.json")), dump.to_string()).unwrap();
    }
    for (route, view) in &after {
        let volatile = differing(&before[route], &before2[route]);
        // Query windows are relative to now and move with the clock (a minute boundary may fall
        // between the two snapshots taken 1 s apart); they say nothing about the data.
        let window = |k: &str| matches!(k.rsplit('/').next(), Some("from" | "to" | "since" | "until" | "generated_at" | "as_of"));
        let changed: Vec<String> = differing(&before2[route], view).into_iter().filter(|k| !covered(&volatile, k) && !window(k)).collect();
        assert!(changed.is_empty(), "attacker traffic changed the victim's {route} at {changed:?}\n before: {:?}\n after: {view:?}", before2[route]);
    }

    // The other project's deletion of a subject with the victim's subject id tombstoned it there
    // only: the victim's own events of that subject are still accepted.
    let late = json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "checkout.viewed", "occurred_at": now_iso(), "subject_id": ids.subject });
    let body = h.ingest(vec![late], web(&ids.release2)).await;
    assert_eq!(body["results"][0]["status"], "accepted", "{body}");

    // Triage of an attacker's issue cannot reach the victim's evidence, whatever the model asks.
    for request in provider.calls() {
        let text = argus_server::triage::fake::conversation_text(&request);
        if text.contains("attacker note") {
            assert!(!text.contains(MARK), "an attacker's triage prompt carries the victim's text");
        }
    }

    // ---- 4. the victim's own credentials reach every route: none of the probes was vacuous ----
    let ordered = ROUTES.iter().filter(|r| r.method == "GET").chain(ROUTES.iter().filter(|r| r.method != "GET"));
    // A build pipeline's routes: with the admin key and with the project's upload key.
    let calls = ordered.flat_map(|route| {
        let creds: Vec<&Cred> = match route.gate {
            Gate::Read | Gate::Write | Gate::Fix => vec![&a_admin],
            Gate::Pipeline | Gate::PipelineFix => vec![&a_admin, &a_upload],
            Gate::Upload => vec![&a_upload],
            _ => vec![],
        };
        creds.into_iter().map(move |cred| (route, cred))
    });
    for (route, cred) in calls {
        let path = fill(route.path, "app", &ids);
        let body = body_for(route.method, route.path, &ids);
        let (status, answer) = send(&h, cred, route.method, &path, body.as_ref()).await;
        let expected_refusal = match (route.method, route.path) {
            // Finalizing waits for the file, which the probe never uploads; the file route checks the hash.
            ("POST", "/v1/artifact-sets/{set_id}/finalize") => Some(409),
            ("PUT", "/v1/artifact-sets/{set_id}/files/{sha256}") => Some(422),
            // The victim's release is recorded as built from its own commit; the probe names another.
            ("POST", "/v1/releases/{release}/commits") => Some(409),
            // The victim's view makes no digest suggestion for its rule: there is nothing to dismiss.
            ("POST", "/api/v1/projects/{project}/noise/suggestions/{suggestion}/dismiss") => Some(404),
            _ => None,
        };
        match expected_refusal {
            Some(code) => assert_eq!(status, code, "victim {} {path}: {answer}", route.method),
            None => assert!((200..300).contains(&status), "victim {} {path} answered {status}: {answer}", route.method),
        }
    }

    // ---- 5. tables, policies, definer functions and grants, enumerated from the catalog -------
    h.server.ledger.flush(&h.db).await.unwrap();
    check_catalog(&h, a.tenant_id, b.tenant_id).await;
}

/// Lists and search parameters: the victim's names as filters find nothing of the victim's.
async fn list_probes(h: &Harness, attackers: &[Attacker], secrets: &Secrets) {
    let ids = &secrets.ids;
    for attacker in attackers {
        for path in [
            format!("{P}/issues?q={}", ids.search),
            format!("{P}/issues?release={}", ids.release2),
            format!("{P}/sessions?subject_id={}", ids.subject),
            format!("{P}/flows?release={}", ids.release2),
            format!("{P}/fix-verifications?state=pending"),
            "/api/v1/projects".to_string(),
            "/api/v1/auth/me".to_string(),
        ] {
            for project in &attacker.projects {
                let path = path.replace("{project}", project);
                let (status, body) = send(h, &attacker.cred, "GET", &path, None).await;
                let leaked = secrets.leaked_in(&path, &body);
                assert!(leaked.is_empty(), "{} GET {path} ({status}) leaked {leaked:?}: {body}", attacker.label);
            }
        }
    }
}

/// Replaces the victim's ids in probe arguments by `ids` (the probe's own set).
fn rebind(args: &Value, ids: &Ids) -> Value {
    let mut out = args.clone();
    for (k, v) in out.as_object_mut().unwrap() {
        *v = match k.as_str() {
            "issue_id" => json!(ids.issue),
            "event_id" => json!(ids.event),
            "session_id" => json!(ids.session),
            "trace_id" => json!(ids.trace),
            "release" => json!(ids.release2),
            "base" => json!(ids.release),
            "target" => json!(ids.release2),
            "artifact_set_id" => json!(ids.set_id),
            "flow" => json!(ids.flow),
            "query" => json!(ids.search),
            _ => v.clone(),
        };
    }
    out
}

/// One `tools/call` over the remote endpoint; returns the envelope the tool answered with.
async fn mcp_call(h: &Harness, credential: &str, tool: &str, args: &Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(credential)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    let json_text = text.lines().find_map(|l| l.strip_prefix("data:")).map(str::trim).unwrap_or(&text);
    let reply: Value = serde_json::from_str(json_text).unwrap_or_else(|_| panic!("MCP {tool} answered {status}: {text}"));
    let Some(content) = reply["result"]["content"][0]["text"].as_str() else {
        return json!({ "rpc": reply });
    };
    serde_json::from_str(content).unwrap_or(Value::String(content.to_string()))
}

#[tokio::test]
async fn isolation_holds_on_every_route_tool_job_and_table() {
    isolation_scenario(false).await;
}

#[tokio::test]
async fn isolation_holds_when_the_schema_owner_is_not_a_superuser() {
    isolation_scenario(true).await;
}

/// The upload key a build pipeline holds (docs/adr/0038) reaches its uploads and the pipeline
/// routes of its own project, and nothing else: every other route of the project refuses it before
/// looking at anything, and so do the project list, the session and the MCP endpoint.
#[tokio::test]
async fn the_upload_key_reaches_only_the_pipeline_routes() {
    let h = Harness::start_options(Options { remote_mcp: true, ..Default::default() }).await;
    let upload = Cred::Key(h.a.upload_key.clone());
    let ids = Ids::random();
    let mut reached = Vec::new();
    for route in ROUTES {
        let pipeline = matches!(route.gate, Gate::Pipeline | Gate::PipelineFix);
        if !pipeline && !matches!(route.gate, Gate::Read | Gate::Write | Gate::Fix) {
            continue;
        }
        let path = fill(route.path, "app", &ids);
        let body = body_for(route.method, route.path, &ids);
        let (status, answer) = send(&h, &upload, route.method, &path, body.as_ref()).await;
        if pipeline {
            // Reached the handler: a random id is "not found" (or the report "matched nothing"), never a refusal.
            assert!(!matches!(status, 401 | 403), "upload key refused on the pipeline route {} {path}: {status} {answer}", route.method);
            reached.push(route.path);
        } else {
            assert_eq!(status, 403, "upload key on {} {path}: {answer}", route.method);
            assert!(answer.to_string().contains("upload keys"), "{} {path}: {answer}", route.method);
        }
    }
    // Canary register / read-back, release monitoring, resolve-check, fix-attempt report, and the
    // reproduction runner's three calls (tests, report a run, its queue).
    assert_eq!(reached.len(), 8, "{reached:?}");
    for path in ["/api/v1/projects", "/api/v1/auth/me"] {
        let (status, answer) = send(&h, &upload, "GET", path, None).await;
        assert_eq!(status, 403, "{path}: {answer}");
    }
    let mcp = h.http.post(h.url("/mcp")).bearer_auth(&h.a.upload_key).json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).send().await.unwrap();
    assert_eq!(mcp.status().as_u16(), 403, "/mcp with an upload key");
    // The canary limits hold for the upload key as for every credential: at most one hour, at
    // most 50 live per project.
    let canary = |ttl: i64| json!({ "release": "web@1.0.0", "platform": "node", "ttl_seconds": ttl });
    let (status, answer) = send(&h, &upload, "POST", "/api/v1/projects/app/canaries", Some(&canary(3601))).await;
    assert_eq!(status, 400, "{answer}");
    // The route probe above registered the first one.
    for n in 1..50 {
        let (status, answer) = send(&h, &upload, "POST", "/api/v1/projects/app/canaries", Some(&canary(3600))).await;
        assert_eq!(status, 201, "canary {n}: {answer}");
    }
    let (status, answer) = send(&h, &upload, "POST", "/api/v1/projects/app/canaries", Some(&canary(900))).await;
    assert_eq!((status, answer["error"]["code"].as_str()), (429, Some("too_many_canaries")), "{answer}");
}

// =============================================================================================
// Catalog
// =============================================================================================

/// Tables without a tenant column or without row level security, and why that is safe.
const NO_RLS: &[(&str, &str)] = &[
    ("_argus_migrations", "schema versions; the runtime role may only read it"),
    ("tenants", "the tenant list itself; read only through credential resolution and the CLI"),
    ("users", "dashboard accounts are global (one login, several memberships); reached by e-mail at sign-in"),
    ("memberships", "user ↔ tenant; read for the signed-in user only"),
    ("user_sessions", "looked up by the hash of the session token"),
    ("oauth_clients", "anonymous OAuth registrations, before any tenant is known; hold no secret"),
    ("jobs", "infrastructure queue (ADR 0004): payload carries ids only; the worker re-enters the job's tenant with tenant_tx"),
    (
        "job_metrics",
        "worker counters (ADR 0027): counts and durations per minute, lane and kind, no payload; the API reads one project with tenant and project in the WHERE clause, admin only",
    ),
];

/// Tenant tables with ENABLE but not FORCE row level security: read by SECURITY DEFINER
/// lookups before the tenant is known. FORCE would bind the owner, so the lookups would find
/// nothing under a plain schema owner. The runtime role is never owner, so the policy binds it.
const NOT_FORCED: &[(&str, &str)] = &[
    ("api_keys", "argus_resolve_api_key"),
    ("mcp_grants", "argus_resolve_mcp_access / argus_find_mcp_refresh"),
    ("mcp_access_tokens", "argus_resolve_mcp_access"),
];

/// SECURITY DEFINER functions the runtime role may execute.
const DEFINERS: &[(&str, &str)] = &[
    ("argus_resolve_api_key", "credential → tenant, before the tenant is known"),
    ("argus_api_key_status", "a refused credential → its own project, kind, revocation / expiry (ingest diagnosis, ADR 0022); ids and times only"),
    ("argus_resolve_mcp_access", "MCP access token → grant, before the tenant is known"),
    ("argus_find_mcp_refresh", "refresh token → grant, before the tenant is known"),
    ("argus_ensure_event_partitions", "creates future weekly partitions (owner-owned)"),
    ("argus_drop_event_partitions", "drops expired weekly partitions"),
];

/// Tables the scenario cannot fill, and why. Every other tenant table must hold rows of the
/// victim, so that "tenant B sees none of them" is not vacuous.
const UNPOPULATED: &[(&str, &str)] = &[
    ("artifact_debug_ids", "a native artifact upload (symbolication tests)"),
    ("alert_deliveries", "the victim's rule never fires (its issue predates it)"),
    ("ingest_drops", "no quota is configured"),
    ("issue_sampled_hours", "needs events of a sampled issue after the setting (noise_controls.rs fills it)"),
    ("release_owner_rules", "no CODEOWNERS uploaded"),
    ("signal_issues", "no performance signal crosses its threshold"),
    ("release_signals", "no performance signal crosses its threshold"),
    ("verdict_candidates", "no verdict is a candidate: no signal or escalation crosses its threshold (release_health.rs fills it)"),
    ("triage_reservations", "reservations are released when a run settles"),
    ("dependency_alert_states", "needs a dependency rule that fires (dependency_alerts.rs::an_error_rate_over_the_window_alerts_once_and_recovers_once)"),
    ("dependency_issues", "needs a dependency rule that fires (dependency_alerts.rs::an_error_rate_over_the_window_alerts_once_and_recovers_once)"),
    ("causal_links", "needs a cross-runtime chain (causal.rs)"),
    ("outcome_issues", "the victim's expectation is still pending when the scenario reads (outcomes.rs and security_scrub.rs open one)"),
];

async fn check_catalog(h: &Harness, victim: Uuid, other: Uuid) {
    let mut su = PgConnection::connect(&h.owner_url).await.unwrap();
    let tables = sqlx::query(
        "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity, pg_get_userbyid(c.relowner)::text,
                EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attname = 'tenant_id' AND NOT a.attisdropped),
                EXISTS (SELECT 1 FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attname = 'project_id' AND NOT a.attisdropped),
                c.relispartition,
                has_table_privilege('argus_app', c.oid, 'SELECT')
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') ORDER BY 1",
    )
    .fetch_all(&mut su)
    .await
    .unwrap();
    let mut policies: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
    for r in sqlx::query("SELECT tablename::text, policyname::text, COALESCE(qual, ''), COALESCE(with_check, '') FROM pg_policies WHERE schemaname = 'public'")
        .fetch_all(&mut su)
        .await
        .unwrap()
    {
        policies.entry(r.get(0)).or_default().push((r.get(1), r.get(2), r.get(3)));
    }
    let expected_qual = "(tenant_id = ( SELECT argus_tenant() AS argus_tenant))";
    let mut inventory = String::from("| Table | Row level security | Tenant / project columns | Verdict |\n|---|---|---|---|\n");
    let mut tenant_tables = Vec::new();
    for row in &tables {
        let (name, rls, force, owner, has_tenant, has_project, partition, app_select): (String, bool, bool, String, bool, bool, bool, bool) =
            (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4), row.get(5), row.get(6), row.get(7));
        assert_ne!(owner, "argus_app", "{name} is owned by the runtime role: RLS would not bind it");
        assert_eq!(owner, h.schema_owner, "{name} is owned by {owner}, not by the migration role");
        if partition {
            // Event partitions: no direct grant; only the RLS-protected parent is reachable.
            assert!(name.starts_with("events_"), "unexpected partition {name}");
            assert!(!app_select, "the runtime role can read partition {name} directly, bypassing the parent's policy");
            continue;
        }
        let verdict = if let Some((_, why)) = NO_RLS.iter().find(|(t, _)| *t == name) {
            assert!(!rls, "{name} is listed without RLS but has it: update NO_RLS");
            format!("no RLS: {why}")
        } else {
            assert!(has_tenant, "table {name} has no tenant_id column and is not in NO_RLS: say why it needs no isolation, or add the column and a policy");
            assert!(rls, "tenant table {name} has row level security disabled");
            let found = policies.get(&name).cloned().unwrap_or_default();
            let expected = vec![("tenant_isolation".to_string(), expected_qual.to_string(), expected_qual.to_string())];
            assert_eq!(found, expected, "{name}: the only policy must be the tenant policy, for reads and writes");
            match NOT_FORCED.iter().find(|(t, _)| *t == name) {
                Some((_, by)) => {
                    assert!(!force, "{name} is listed as ENABLE-only but is FORCEd: update NOT_FORCED");
                    format!("tenant policy, ENABLE (definer lookup {by})")
                }
                None => {
                    assert!(force, "tenant table {name} does not FORCE row level security and is not in NOT_FORCED");
                    "tenant policy, FORCE".to_string()
                }
            }
        };
        if has_tenant && !NO_RLS.iter().any(|(t, _)| *t == name) {
            tenant_tables.push(name.clone());
        }
        let cols = match (has_tenant, has_project) {
            (true, true) => "tenant_id, project_id",
            (true, false) => "tenant_id",
            (false, true) => "project_id",
            (false, false) => "—",
        };
        inventory.push_str(&format!(
            "| `{name}` | {} | {cols} | {verdict} |\n",
            if rls && force {
                "ENABLE + FORCE"
            } else if rls {
                "ENABLE"
            } else {
                "off"
            }
        ));
    }
    for (name, _) in NO_RLS.iter().chain(NOT_FORCED).chain(UNPOPULATED) {
        assert!(tables.iter().any(|r| r.get::<String, _>(0) == *name), "{name} is listed here but is not a table any more");
    }

    // Behaviour, as the runtime role: bound to the victim the scenario's rows are there; bound to
    // another tenant, or to none, not one of them is visible, even without a WHERE clause.
    let mut empty = Vec::new();
    for table in &tenant_tables {
        let count = |tenant: Option<Uuid>| {
            let table = table.clone();
            async move {
                let mut tx = match tenant {
                    Some(t) => h.db.tenant_tx(t).await.unwrap(),
                    None => h.db.pool().begin().await.unwrap(),
                };
                let sql = format!("SELECT count(*) FROM {table} WHERE tenant_id = '{victim}'");
                sqlx::query(sqlx::AssertSqlSafe(sql)).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
            }
        };
        let own = count(Some(victim)).await;
        if own == 0 {
            empty.push(table.clone());
        }
        assert_eq!(count(Some(other)).await, 0, "{table}: the victim's rows are visible to another tenant");
        assert_eq!(count(None).await, 0, "{table}: the victim's rows are visible without a tenant binding");
    }
    let unlisted: Vec<&String> = empty.iter().filter(|t| !UNPOPULATED.iter().any(|(u, _)| u == t)).collect();
    let stale: Vec<&str> = UNPOPULATED.iter().map(|(t, _)| *t).filter(|t| !empty.iter().any(|e| e == t)).collect();
    assert!(stale.is_empty(), "UNPOPULATED lists tables the scenario does fill now; remove them: {stale:?}");
    assert!(
        unlisted.is_empty(),
        "the scenario left these tenant tables empty for the victim, so their isolation check is vacuous: {unlisted:?} (populate them, or list them in UNPOPULATED with the test that covers them)"
    );

    // The runtime role: plain, owns nothing, cannot create objects, holds no table privilege
    // beyond DML, and executes exactly the listed definer functions.
    let role: (bool, bool, bool, bool) = sqlx::query("SELECT rolsuper, rolbypassrls, rolcreaterole, rolcreatedb FROM pg_roles WHERE rolname = 'argus_app'")
        .fetch_one(&mut su)
        .await
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .unwrap();
    assert_eq!(role, (false, false, false, false), "argus_app must be a plain role");
    let can_create: bool = sqlx::query("SELECT has_schema_privilege('argus_app', 'public', 'CREATE')").fetch_one(&mut su).await.unwrap().get(0);
    assert!(!can_create, "argus_app can create objects in schema public");
    let extra: Vec<String> = sqlx::query(
        "SELECT table_name || ':' || privilege_type FROM information_schema.role_table_grants
         WHERE grantee = 'argus_app' AND privilege_type NOT IN ('SELECT', 'INSERT', 'UPDATE', 'DELETE') ORDER BY 1",
    )
    .fetch_all(&mut su)
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    assert!(extra.is_empty(), "argus_app holds {extra:?}");
    let definers: Vec<(String, bool, bool, bool)> = sqlx::query(
        "SELECT p.proname::text, has_function_privilege('argus_app', p.oid, 'EXECUTE'),
                has_function_privilege('public', p.oid, 'EXECUTE'),
                EXISTS (SELECT 1 FROM unnest(COALESCE(p.proconfig, '{}')) c WHERE c LIKE 'search_path=%')
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'public' AND p.prosecdef ORDER BY 1",
    )
    .fetch_all(&mut su)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect();
    for (name, app, public, pinned) in &definers {
        assert!(DEFINERS.iter().any(|(d, _)| d == name), "SECURITY DEFINER function {name} is not reviewed: add it to DEFINERS with its reason");
        assert!(*app, "argus_app cannot execute {name}");
        assert!(!*public, "PUBLIC can execute the definer function {name}");
        assert!(*pinned, "definer function {name} does not pin search_path");
    }
    assert_eq!(definers.len(), DEFINERS.len(), "a listed definer function no longer exists: {definers:?}");
    if !h.schema_owner.ends_with("_owner") {
        check_doc_section("tables", &inventory);
    }
}
