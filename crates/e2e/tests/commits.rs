//! Suspect commits and code ownership (P3 F2, docs/adr/0012): commit data uploaded by a build,
//! real ingest, real symbolication with the source-map fixture, real Postgres under row level
//! security. The commit data itself is written here by hand — the repository side is tested
//! against real git repositories in `packages/build-tools/test/commits.test.ts`.

use argus_e2e::{Harness, Tenant, fixtures, now_iso, schema};
use argus_server::ServerConfig;
use argus_server::triage::evidence::{Evidence, ProjectEvidence, RefIndex};
use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::sqlx;
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const R1: &str = "web@1.0.0";
const R2: &str = "web@1.0.1";
const R3: &str = "web@1.0.2";
const SET: &str = "web-build-0001";

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

/// A full commit id made from a short label: `sha("c3")` is the same everywhere in a test.
fn sha(label: &str) -> String {
    let hex: String = label.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{hex:0<40}")
}

fn web(release: &str) -> Value {
    json!({ "release": release, "environment": "production", "platform": "web" })
}

/// The minified fixture's real stack (fixtures/js/dist/stack.json). Resolved through the source
/// map it is `validateOffer` at src/offer.ts:16, called from `submitOffer` at src/app.ts:4.
fn js_error(session: Uuid) -> Value {
    let frame =
        |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": column });
    json!({
        "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "subject_id": "user-1", "artifact_set_id": SET,
        "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": "OfferLimitError", "message": "Offer for listing L-42 exceeds the limit",
            "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] } }] }
    })
}

async fn upload_source_maps(h: &Harness) {
    let dist = fixtures().join("js/dist");
    let manifest = json!({
        "schema_version": 1, "artifact_set_id": SET, "platform": "web", "release": R2,
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
                  { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }]
    });
    let files = [
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ];
    h.upload_set(&h.a, manifest, &files).await;
    h.drain().await;
}

async fn sessions(h: &Harness, release: &str, n: usize) -> Vec<Uuid> {
    let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
    let events = ids
        .iter()
        .map(|s| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": s }))
        .collect();
    h.ingest(events, web(release)).await;
    ids
}

/// `clean` sessions of R1 without the error, then `total` sessions of R2 with the offer error in
/// `affected` of them. Returns the issue id.
async fn regression(h: &Harness, clean: usize, total: usize, affected: usize) -> String {
    if clean > 0 {
        sessions(h, R1, clean).await;
        h.drain().await;
    }
    let ids = sessions(h, R2, total).await;
    h.ingest(ids[..affected].iter().map(|s| js_error(*s)).collect(), web(R2)).await;
    h.drain().await;
    issue_id(h).await
}

/// The offer issue. Asked again after the source maps arrive: symbolication regroups it.
async fn issue_id(h: &Harness) -> String {
    let list = h.get("/issues?q=OfferLimitError").await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue: {list}")).to_string()
}

fn file(path: &str, hunks: Value) -> Value {
    json!({ "path": path, "change": "modified", "hunks": hunks })
}

fn commit(label: &str, parent: &str, subject: &str, files: Value) -> Value {
    json!({ "sha": sha(label), "parents": [sha(parent)], "author": { "name": format!("Dev {label}"), "email": format!("{label}@example.com") },
            "committed_at": "2026-11-13T10:00:00Z", "subject": subject, "files": files })
}

fn upload_body(head: &str, base: Option<&str>, commits: Value) -> Value {
    json!({ "schema_version": 1, "head_sha": sha(head), "base_sha": base.map(sha), "platform": "web", "environment": "production", "path_prefix": "",
            "identity": "name", "range": { "complete": base.is_some() }, "commits": commits })
}

async fn post_commits(h: &Harness, key: &str, release: &str, body: &Value) -> (u16, Value) {
    let res = h.http.post(h.url(&format!("/v1/releases/{release}/commits"))).bearer_auth(key).json(body).send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn upload_commits(h: &Harness, release: &str, body: &Value) -> Value {
    let (status, answer) = post_commits(h, &h.a.upload_key, release, body).await;
    assert!(status == 200 || status == 201, "commit upload for {release} refused ({status}): {answer}");
    answer
}

/// The history of the scenario. R1 was built from `c0`. Between it and R2 (built from `c5`):
///   c1  changes src/offer.ts far below the failing line          → same file only
///   c2  changes src/offer.ts line 2                              → near the failing line
///   c3  changes src/offer.ts lines 15-17 (the failing line 16)   → the failing line
///   c4  changes README.md and docs                               → unrelated
///   c5  changes src/app.ts line 4 (the caller's line)            → a caller's line
async fn upload_history(h: &Harness) {
    upload_commits(h, R1, &upload_body("c0", None, json!([commit("c0", "root", "Initial import", json!([file("src/offer.ts", json!([[1, 17, 0, 0]]))]))])))
        .await;
    let mut body = upload_body(
        "c5",
        Some("c0"),
        json!([
            commit("c5", "c4", "Log every submitted offer", json!([file("src/app.ts", json!([[4, 1, 4, 1]]))])),
            commit(
                "c4",
                "c3",
                "Docs: describe the offer limit",
                json!([file("README.md", json!([[1, 2, 1, 1]])), file("docs/limits.md", json!([[1, 9, 0, 0]]))])
            ),
            commit("c3", "c2", "Lower the offer limit to 1000", json!([file("src/offer.ts", json!([[15, 3, 15, 2]]))])),
            commit("c2", "c1", "Rename the Offer fields", json!([file("src/offer.ts", json!([[2, 1, 2, 1]]))])),
            commit("c1", "c0", "Add a currency table", json!([file("src/offer.ts", json!([[100, 4, 100, 0]]))])),
        ]),
    );
    body["owners"] = json!({ "source": ".github/CODEOWNERS", "truncated": false, "skipped_lines": 0, "rules": [
        { "pattern": "*", "owners": ["@acme/everyone"], "line": 1 },
        { "pattern": "/src/", "owners": ["@acme/web"], "line": 2 },
        { "pattern": "/src/offer.ts", "owners": ["@acme/payments", "payments-lead@example.com"], "line": 3 },
    ] });
    let answer = upload_commits(h, R2, &body).await;
    assert_eq!((answer["status"].as_str(), answer["received"]["commits"].as_i64(), answer["owners"]["rules"].as_i64()), (Some("recorded"), Some(5), Some(3)));
}

async fn suspects(h: &Harness, issue: &str) -> Value {
    h.get(&format!("/issues/{issue}/suspect-commits")).await
}

fn labels(list: &Value) -> Vec<(String, String)> {
    let label = |sha_: &str| ["c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "fx"].into_iter().find(|l| sha(l) == sha_).unwrap_or("?").to_string();
    list.as_array().unwrap().iter().map(|c| (label(c["sha"].as_str().unwrap()), c["strength"].as_str().unwrap().to_string())).collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[tokio::test]
async fn the_commit_that_changed_the_failing_line_ranks_first_with_its_evidence_and_owners() {
    let h = start().await;
    // 30 clean sessions of R1, the error in 5 of 30 sessions of R2: ADR 0007 calls it `introduced`.
    regression(&h, 30, 30, 5).await;
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;
    upload_history(&h).await;

    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!(d["status"], "suspects", "{answer:#}");
    // In which release it appeared, on what basis, and the release before it.
    assert_eq!(
        (d["release"]["target"].as_str(), d["release"]["basis"].as_str(), d["release"]["basis_is_verdict"].as_bool(), d["release"]["baseline"].as_str()),
        (Some(R2), Some("introduced"), Some(true), Some(R1))
    );
    assert_eq!((d["release"]["head_sha"].as_str(), d["release"]["baseline_head_sha"].as_str()), (Some(sha("c5").as_str()), Some(sha("c0").as_str())));
    assert_eq!((d["range"]["complete"].as_bool(), d["range"]["commits"].as_i64()), (Some(true), Some(5)));

    // Strongest first: the failing line, a caller's line, then the same file. c2 changed line 2,
    // 14 lines from the failing line — but in the `Offer` interface, not in `validateOffer`, whose
    // extent (lines 14-18) symbolication read from the source map's original source: same file only.
    assert_eq!(labels(&d["suspects"]), pairs(&[("c3", "line_overlap"), ("c5", "line_overlap"), ("c2", "file_overlap"), ("c1", "file_overlap")]));
    // Unrelated commits are in the range, and are not suspects.
    assert_eq!(labels(&d["in_range_no_overlap"]), pairs(&[("c4", "in_range_only")]));
    assert_eq!(d["counts"], json!({ "in_range": 5, "suspects": 4, "no_overlap": 1, "not_compared": 0 }));

    // The evidence of the first suspect: which frame, which hunk, what kind of overlap.
    let top = &d["suspects"][0];
    assert_eq!(
        (top["rank"].as_i64(), top["subject"].as_str(), top["author"]["name"].as_str()),
        (Some(1), Some("Lower the offer limit to 1000"), Some("Dev c3"))
    );
    assert!(top["author"]["email"].is_null(), "the build declared identity `name`: no e-mail is stored");
    let e = &top["evidence"][0];
    assert_eq!((e["overlap"].as_str(), e["detail"].as_str(), e["frame"]["role"].as_str()), (Some("line_overlap"), Some("changed_lines"), Some("failure_site")));
    assert_eq!(
        (e["frame"]["file"].as_str(), e["frame"]["line"].as_u64(), e["frame"]["resolution"].as_str()),
        (Some("src/offer.ts"), Some(16), Some("resolved"))
    );
    assert_eq!(
        (e["hunk"].clone(), e["hunk_in_failing_build"].clone(), e["path_match"].as_str()),
        (json!({ "start": 15, "lines": 3 }), json!({ "start": 15, "end": 17 }), Some("path_prefix"))
    );
    assert!(e["frame_ref"].as_str().unwrap().starts_with("frame:") && e["basis"].as_str().unwrap().contains("contain the frame's line"));
    // The caller's commit overlaps the caller frame, not the failure site.
    let caller = &d["suspects"][1]["evidence"][0];
    assert_eq!(
        (caller["frame"]["file"].as_str(), caller["frame"]["line"].as_u64(), caller["frame"]["role"].as_str()),
        (Some("src/app.ts"), Some(4), Some("caller"))
    );
    // A change near the line but outside the failing function is said to be so.
    let near = &d["suspects"][2]["evidence"][0];
    assert_eq!((near["overlap"].as_str(), near["function_basis"].clone()), (Some("file_overlap"), Value::Null));
    assert!(near["basis"].as_str().unwrap().contains("outside the function that contains the frame's line"), "{near}");
    assert_eq!(e["frame"]["function_lines"], json!({ "start": 14, "end": 18 }));
    assert_eq!((e["frame"]["function"].as_str(), d["suspects"][0]["function_basis"].clone()), (Some("validateOffer"), Value::Null));
    assert_eq!(d["suspects"][3]["evidence"][0]["hunk_in_failing_build"], Value::Null);
    // No number pretends to be a probability.
    let text = answer.to_string();
    assert!(!text.contains("\"confidence\"") && !text.contains("\"score\"") && !text.contains("probability\":"));
    assert!(answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("ordinal evidence, not probabilities")));
    assert!(answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("untrusted text")));
    assert_eq!(answer["coverage"]["proximity_lines"], 20);
    // Every commit the answer shows can be cited, and nothing else.
    let refs = answer["evidence_refs"].as_array().unwrap();
    for label in ["c1", "c2", "c3", "c4", "c5"] {
        assert!(refs.contains(&json!(format!("commit:{}", sha(label)))), "{label} is not citable");
    }
    assert!(!refs.contains(&json!(format!("commit:{}", sha("c0")))), "the baseline's commit is not in the range");

    // Owners: the last matching CODEOWNERS rule of the failing build, as opaque strings.
    let owners = &d["owners"];
    assert_eq!((owners["status"].as_str(), owners["source"].as_str(), owners["release"].as_str()), (Some("resolved"), Some(".github/CODEOWNERS"), Some(R2)));
    let site = &owners["files"][0];
    assert_eq!((site["file"].as_str(), site["repo_path"].as_str(), site["role"].as_str()), (Some("src/offer.ts"), Some("src/offer.ts"), Some("failure_site")));
    assert_eq!((site["owners"].clone(), site["rule"]["pattern"].as_str()), (json!(["@acme/payments", "payments-lead@example.com"]), Some("/src/offer.ts")));
    assert_eq!(
        (site["last_changed_in_range"]["file"]["sha"].as_str(), site["last_changed_in_range"]["line"]["sha"].as_str()),
        (Some(sha("c3").as_str()), Some(sha("c3").as_str()))
    );
    let app = owners["files"].as_array().unwrap().iter().find(|f| f["file"] == "src/app.ts").expect("the caller's file");
    assert_eq!((app["owners"].clone(), app["last_changed_in_range"]["file"]["sha"].as_str()), (json!(["@acme/web"]), Some(sha("c5").as_str())));
    assert!(owners["note"].as_str().unwrap().contains("not a blame"));

    // --- the other surfaces carry the same answer ---
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    let summary = &bundle["data"]["suspect_commits"];
    assert_eq!(
        (summary["status"].as_str(), summary["suspects"][0]["sha"].as_str(), summary["suspects"][0]["strength"].as_str()),
        (Some("suspects"), Some(sha("c3").as_str()), Some("line_overlap"))
    );
    assert_eq!(summary["owners"][0]["owners"], json!(["@acme/payments", "payments-lead@example.com"]));
    assert!(bundle["evidence_refs"].as_array().unwrap().contains(&json!(format!("commit:{}", sha("c3")))));

    let handoff = h.get(&format!("/issues/{issue}/handoff")).await;
    let doc = &handoff["data"];
    let handoff_schema: Value =
        serde_json::from_slice(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/handoff-v1.schema.json")).unwrap()).unwrap();
    let errors = schema::violations(&handoff_schema, doc);
    assert!(errors.is_empty(), "the handoff violates its schema:\n{}", errors.join("\n"));
    assert_eq!(doc["schema_version"], 1);
    let code = &doc["code"];
    assert_eq!(
        (code["suspect_commits"]["status"].as_str(), code["suspect_commits"]["label"].as_str()),
        (Some("suspects"), Some("overlap evidence, needs verification"))
    );
    assert_eq!(labels(&code["suspect_commits"]["suspects"])[0], ("c3".to_string(), "line_overlap".to_string()));
    assert_eq!(code["owners"]["files"][0]["owners"], json!(["@acme/payments", "payments-lead@example.com"]));
    assert!(doc["evidence_refs"].as_array().unwrap().contains(&json!(format!("commit:{}", sha("c3")))));
    assert!(doc["untrusted"]["fields"].as_array().unwrap().contains(&json!("code.suspect_commits.suspects[]")));
    assert!(doc["constraints"]["known"].as_array().unwrap().iter().any(|k| k.as_str().unwrap().contains("CODEOWNERS")));
    let markdown = h
        .http
        .get(h.url(&format!("/api/v1/projects/app/issues/{issue}/handoff?format=markdown")))
        .bearer_auth(&h.a.read_key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        markdown.contains("## Suspect commits — overlap evidence, needs verification")
            && markdown.contains("**line_overlap**")
            && markdown.contains("`@acme/payments`"),
        "{markdown}"
    );

    // The triage agent reads the same answer through its tool set and may cite the commits it saw.
    let project = h.db.find_project(h.a.tenant_id, "app").await.unwrap().unwrap();
    let evidence = ProjectEvidence { db: h.db.clone(), project, issue_id: issue.parse().unwrap() };
    let envelope = evidence.call("get_suspect_commits", &json!({})).await.expect("tool call");
    // The commits and their subjects, not people: author names and owner strings stay out of
    // what a model provider receives.
    let seen = envelope.to_string();
    assert!(
        seen.contains("Lower the offer limit to 1000") && !seen.contains("Dev c3") && !seen.contains("@acme/") && !seen.contains("payments-lead@example.com")
    );
    let agent_bundle = evidence.call("get_investigation_bundle", &json!({})).await.expect("bundle");
    let seen = agent_bundle.to_string();
    assert!(agent_bundle["data"]["suspect_commits"]["suspects"][0]["sha"].is_string() && !seen.contains("Dev c") && !seen.contains("@acme/"));
    let mut index = RefIndex::default();
    index.harvest(&envelope);
    assert!(index.contains(&format!("commit:{}", sha("c3"))) && index.contains(&format!("commit:{}", sha("c5"))));
    assert!(!index.contains(&format!("commit:{}", sha("zz"))), "a commit Argus never showed does not resolve");
    assert!(evidence.call("get_suspect_commits", &json!({ "issue_id": "other" })).await.unwrap_err().contains("unknown parameter"));

    // --- what the release's build uploaded, as a list ---
    let listed = h.get(&format!("/releases/{R2}/commits")).await;
    let l = &listed["data"];
    assert_eq!(
        (l["recorded"].as_bool(), l["head_sha"].as_str(), l["base_sha"].as_str(), l["commits"].as_i64()),
        (Some(true), Some(sha("c5").as_str()), Some(sha("c0").as_str()), Some(5))
    );
    assert_eq!(
        l["commit_list"].as_array().unwrap().iter().map(|c| c["subject"].as_str().unwrap()).collect::<Vec<_>>()[..2],
        ["Log every submitted offer", "Docs: describe the offer limit"]
    );
    assert_eq!((l["commit_list"][1]["files_changed"].as_i64(), l["owner_rules"].as_array().unwrap().len()), (Some(2), 3));
    assert!(l["commit_list"][0]["files"].is_null());
    let with_files = h.get(&format!("/releases/{R2}/commits?files=true")).await;
    assert_eq!(with_files["data"]["commit_list"][0]["files"][0]["path"], "src/app.ts");
    let unknown = h.get("/releases/web@9.9.9/commits").await;
    assert_eq!(unknown["data"]["recorded"], false);
    assert!(unknown["warnings"][0].as_str().unwrap().contains("No commit data was uploaded"));

    // Asking about a release the issue was never seen in is refused, not guessed.
    let (status, body) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits?release={R1}")).await;
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("release_not_seen")));
}

#[tokio::test]
async fn an_empty_or_weak_answer_says_why() {
    let h = start().await;
    // Too little traffic for a verdict, and no source maps yet.
    let issue = regression(&h, 3, 3, 1).await;

    // --- nothing was uploaded for the release ---
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!((d["status"].as_str(), d["suspects"].clone(), d["range"]["complete"].as_bool()), (Some("no_commit_data"), json!([]), Some(false)));
    assert!(d["summary"].as_str().unwrap().contains(&format!("No commit data was uploaded for release {R2}")), "{d}");
    assert_eq!(
        (d["release"]["target"].as_str(), d["release"]["basis"].as_str(), d["release"]["basis_is_verdict"].as_bool()),
        (Some(R2), Some("first_seen"), Some(false))
    );
    assert!(answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("WEAK BASIS: no release verdict exists")));
    assert_eq!(d["owners"]["status"], "no_commit_data");
    // The bundle lists it among its uncertainties instead of staying silent.
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(bundle["data"]["suspect_commits"]["status"], "no_commit_data");
    assert!(bundle["data"]["uncertainties"].as_array().unwrap().iter().any(|u| u.as_str().unwrap().starts_with("suspect commits: No commit data")));

    // --- commits are there, but no frame is resolved: nothing to match them against ---
    upload_history(&h).await;
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!(
        (d["status"].as_str(), d["suspects"].clone(), d["frames"]["unresolved"].as_i64(), d["frames"]["usable"].as_i64()),
        (Some("unresolved_frames"), json!([]), Some(4), Some(0))
    );
    assert!(d["summary"].as_str().unwrap().contains("None of the 4 in-app frame(s) is resolved to a source location"), "{d}");
    assert_eq!(d["in_range_not_compared"].as_array().unwrap().len(), 5);
    assert_eq!((d["in_range_no_overlap"].clone(), d["range"]["complete"].as_bool()), (json!([]), Some(true)));
    assert_eq!(d["owners"]["files"], json!([]));

    // --- with the source maps the same commits are ranked; the basis stays weak and says so ---
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;
    let answer = suspects(&h, &issue).await;
    assert_eq!((answer["data"]["status"].as_str(), answer["data"]["release"]["basis"].as_str()), (Some("suspects"), Some("first_seen")));
    assert_eq!(labels(&answer["data"]["suspects"])[0], ("c3".to_string(), "line_overlap".to_string()));
    assert!(answer["data"]["release"]["basis_note"].as_str().unwrap().starts_with("WEAK BASIS"));
}

#[tokio::test]
async fn a_previous_release_that_reported_nothing_still_brackets_the_range_its_build_declared() {
    let h = start().await;
    // R1 ran clean and silent: not one event, so the release order does not know it. Its build
    // uploaded commits, though, and R2's build started from its commit.
    regression(&h, 0, 2, 1).await;
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;
    upload_history(&h).await;
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!(
        (d["status"].as_str(), d["release"]["baseline"].as_str(), d["release"]["baseline_basis"].as_str()),
        (Some("suspects"), Some(R1), Some("previous_build")),
        "{answer:#}"
    );
    assert_eq!(
        (d["range"]["complete"].as_bool(), d["range"]["commits"].as_i64(), d["release"]["baseline_head_sha"].as_str()),
        (Some(true), Some(5), Some(sha("c0").as_str()))
    );
    assert_eq!(labels(&d["suspects"])[0], ("c3".to_string(), "line_overlap".to_string()));
    // The bracket is the build's declaration, not an observation, and the answer says so.
    let reasons = d["range"]["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(
        reasons.contains("No earlier release of this environment + platform has reported events")
            && reasons.contains("cannot say the issue was absent before these commits"),
        "{reasons}"
    );
    assert!(d["summary"].as_str().unwrap().contains(&format!("between {R1} and {R2}")));
    assert!(!answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("INCOMPLETE")));
}

#[tokio::test]
async fn incomplete_ranges_rollbacks_and_code_free_regressions_are_stated() {
    let h = start().await;
    regression(&h, 30, 30, 5).await;
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;

    // --- the baseline has no commit data: the range cannot be bracketed ---
    let mut shallow = upload_body("c5", None, json!([commit("c5", "c4", "Log every submitted offer", json!([file("README.md", json!([[1, 1, 1, 1]]))]))]));
    shallow["range"] = json!({ "complete": false, "reason": "shallow_clone" });
    shallow["commits"][0]["diff_unavailable"] = json!("shallow_boundary");
    shallow["commits"][0]["files"] = json!([]);
    upload_commits(&h, R2, &shallow).await;
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!((d["status"].as_str(), d["range"]["complete"].as_bool(), d["release"]["baseline"].clone()), (Some("no_overlap"), Some(false), Value::Null));
    let reasons = d["range"]["reasons"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(
        reasons.contains("ran in a shallow clone") && reasons.contains("None of the 1 earlier release(s)") && reasons.contains("could not send a diff"),
        "{reasons}"
    );
    assert!(answer["warnings"][0].as_str().unwrap().starts_with("The commit range is INCOMPLETE"));
    assert!(d["summary"].as_str().unwrap().contains("or a commit the incomplete range does not show"));
    assert_eq!(d["owners"]["status"], "no_owner_rules");

    // --- the build runs again with full history: the complete range replaces the incomplete one ---
    upload_commits(&h, R1, &upload_body("c0", None, json!([commit("c0", "root", "Initial import", json!([]))]))).await;
    let full = upload_body(
        "c5",
        Some("c0"),
        json!([
            commit("c5", "c4", "Log every submitted offer", json!([file("README.md", json!([[1, 1, 1, 1]]))])),
            commit("c4", "c0", "Bump the lockfile", json!([file("pnpm-lock.yaml", json!([[10, 4, 10, 4]]))])),
        ]),
    );
    assert_eq!(upload_commits(&h, R2, &full).await["status"], "replaced_incomplete_range");
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    // A complete range without a single change on the failing path: said in so many words.
    assert_eq!(
        (d["status"].as_str(), d["range"]["complete"].as_bool(), d["range"]["commits"].as_i64(), d["suspects"].clone()),
        (Some("no_overlap"), Some(true), Some(2), json!([]))
    );
    assert!(d["summary"].as_str().unwrap().contains("no code change overlaps it. The cause may be configuration, data, a dependency or traffic"), "{d}");
    assert_eq!(labels(&d["in_range_no_overlap"]), pairs(&[("c5", "in_range_only"), ("c4", "in_range_only")]));
    assert!(!answer["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("INCOMPLETE")));

    // --- a later release built from the same commit: no code changed at all ---
    let ids = sessions(&h, R3, 30).await;
    h.ingest(ids[..20].iter().map(|s| js_error(*s)).collect(), web(R3)).await;
    h.drain().await;
    upload_commits(&h, R3, &upload_body("c5", Some("c5"), json!([]))).await;
    let (status, same) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits?release={R3}")).await;
    assert_eq!(status, 200, "{same}");
    let d = &same["data"];
    assert_eq!(
        (d["status"].as_str(), d["release"]["basis"].as_str(), d["release"]["baseline"].as_str(), d["range"]["commits"].as_i64()),
        (Some("no_overlap"), Some("requested"), Some(R2), Some(0))
    );
    assert!(d["summary"].as_str().unwrap().contains("were built from the same commit"), "{d}");
    assert_eq!(d["range"]["complete"], true);

    // --- a rollback: the next release is built from the commit R1 already had ---
    const R4: &str = "web@1.0.3";
    h.ingest(vec![js_error(Uuid::now_v7())], web(R4)).await;
    h.drain().await;
    // Its build finds no earlier build's commit in its own history and lists what it has.
    let mut rolled = upload_body("c0", None, json!([commit("c0", "root", "Initial import", json!([]))]));
    rolled["range"] = json!({ "complete": false, "reason": "base_not_found" });
    upload_commits(&h, R4, &rolled).await;
    let (_, back) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits?release={R4}")).await;
    let d = &back["data"];
    assert_eq!(
        (d["status"].as_str(), d["release"]["baseline"].as_str(), d["range"]["commits"].as_i64(), d["suspects"].clone()),
        (Some("no_overlap"), Some(R3), Some(0), json!([])),
        "{back:#}"
    );
    assert!(d["summary"].as_str().unwrap().contains(&format!("which the earlier release {R1} already contained (a rollback")), "{d}");
    // Old commits are not presented as what the release brought.
    assert_eq!((d["in_range_no_overlap"].clone(), d["in_range_not_compared"].clone()), (json!([]), json!([])));
}

#[tokio::test]
async fn a_range_is_followed_from_build_to_build_and_stops_at_the_baseline() {
    let h = start().await;
    // R1 clean, R2 clean, the error first in R3.
    sessions(&h, R1, 30).await;
    h.drain().await;
    sessions(&h, R2, 30).await;
    h.drain().await;
    let ids = sessions(&h, R3, 30).await;
    h.ingest(ids[..6].iter().map(|s| js_error(*s)).collect(), web(R3)).await;
    h.drain().await;
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;

    // R1 ← c0. A build that is not a release of this environment (a preview) took c1 and c2.
    // R2 ← c3 was built on top of the preview; R3 ← c5 lists what came after R2.
    upload_commits(&h, R1, &upload_body("c0", None, json!([commit("c0", "root", "Initial import", json!([]))]))).await;
    upload_commits(
        &h,
        "preview-17",
        &upload_body(
            "c2",
            Some("c0"),
            json!([
                commit("c2", "c1", "Preview work", json!([file("src/offer.ts", json!([[16, 1, 16, 1]]))])),
                commit("c1", "c0", "More preview work", json!([file("src/app.ts", json!([[4, 1, 4, 1]]))])),
            ]),
        ),
    )
    .await;
    upload_commits(&h, R2, &upload_body("c3", Some("c2"), json!([commit("c3", "c2", "Release prep", json!([file("README.md", json!([[1, 1, 1, 1]]))]))])))
        .await;
    upload_commits(
        &h,
        R3,
        &upload_body(
            "c5",
            Some("c3"),
            json!([
                commit("c5", "c4", "Reformat", json!([file("src/offer.ts", json!([[1, 3, 0, 0]]))])),
                commit("c4", "c3", "Raise the limit check", json!([file("src/offer.ts", json!([[13, 1, 13, 1]]))])),
            ]),
        ),
    )
    .await;

    // Introduced in R3 against R2: exactly R3's own commits, although older commits touched the same line.
    let answer = suspects(&h, &issue).await;
    let d = &answer["data"];
    assert_eq!((d["release"]["target"].as_str(), d["release"]["basis"].as_str(), d["release"]["baseline"].as_str()), (Some(R3), Some("introduced"), Some(R2)));
    assert_eq!((d["range"]["complete"].as_bool(), d["range"]["commits"].as_i64()), (Some(true), Some(2)));
    // c4 changed line 13; c5 then inserted three lines above it: in the failing build that is line 16.
    // c5's own lines (1-3) are outside validateOffer: the same file, not the same function.
    assert_eq!(labels(&d["suspects"]), pairs(&[("c4", "line_overlap"), ("c5", "file_overlap")]));
    assert_eq!(d["suspects"][0]["evidence"][0]["hunk_in_failing_build"], json!({ "start": 16, "end": 16 }));
    assert_eq!(d["suspects"][0]["evidence"][0]["hunk"], json!({ "start": 13, "lines": 1 }));

    // Asked about R2 (baseline R1): its build started from the preview's commit, so the range is
    // followed through the preview build back to R1's commit — three commits, complete.
    sessions(&h, R2, 1).await;
    h.ingest(vec![js_error(Uuid::now_v7())], web(R2)).await;
    h.drain().await;
    let (_, earlier) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits?release={R2}")).await;
    let d = &earlier["data"];
    assert_eq!(
        (d["release"]["baseline"].as_str(), d["range"]["complete"].as_bool(), d["range"]["commits"].as_i64()),
        (Some(R1), Some(true), Some(3)),
        "{earlier:#}"
    );
    assert_eq!(d["range"]["uploads"].as_array().unwrap().iter().map(|u| u["release"].as_str().unwrap()).collect::<Vec<_>>(), [R2, "preview-17"]);
    assert_eq!(labels(&d["suspects"]), pairs(&[("c2", "line_overlap"), ("c1", "line_overlap")]));
    assert_eq!(labels(&d["in_range_no_overlap"]), pairs(&[("c3", "in_range_only")]));
}

#[tokio::test]
async fn a_reported_fix_commit_seen_in_a_later_release_is_marked_as_observed() {
    let h = start().await;
    regression(&h, 30, 30, 5).await;
    upload_source_maps(&h).await;
    let issue = issue_id(&h).await;
    upload_history(&h).await;
    let fix = h.db.create_api_key(h.a.tenant_id, Some(h.a.project_id), KeyKind::Fix, "runner").await.unwrap();
    let send = |method: reqwest::Method, path: String, body: Option<Value>| {
        let mut req = h.http.request(method, h.url(&format!("/api/v1/projects/app{path}"))).bearer_auth(&fix);
        if let Some(body) = body {
            req = req.json(&body);
        }
        async move {
            let res = req.send().await.unwrap();
            (res.status().as_u16(), res.json::<Value>().await.unwrap_or(Value::Null))
        }
    };

    // The runner reports the head of its branch; the squash merge produced another commit, `fx`.
    let (status, created) = send(
        reqwest::Method::POST,
        format!("/issues/{issue}/fix-attempts"),
        Some(json!({ "pr_url": "https://github.com/acme/app/pull/12", "commit_sha": sha("br") })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["data"]["id"].as_str().unwrap().to_string();
    // Nothing has listed the commit: merge and release would be the reporter's word.
    assert_eq!(created["data"]["observed"]["state"], "not_observed");
    assert!(created["data"]["observed"]["statement"].as_str().unwrap().contains("remain the reporter's statement"));
    let one = format!("/issues/{issue}/fix-attempts/{id}");
    // The merge commit is reported abbreviated, as people paste it.
    let (status, merged) = send(reqwest::Method::PATCH, one.clone(), Some(json!({ "state": "merged", "merge_commit_sha": sha("fx")[..12] }))).await;
    assert_eq!((status, merged["data"]["observed"]["state"].as_str()), (200, Some("not_observed")), "{merged}");

    // The next release's build lists its commits — the fix commit among them.
    upload_commits(
        &h,
        R3,
        &upload_body(
            "c7",
            Some("c5"),
            json!([
                commit("c7", "fx", "Unrelated cleanup", json!([file("README.md", json!([[1, 1, 1, 1]]))])),
                commit("fx", "c5", "Fix the offer limit (#12)", json!([file("src/offer.ts", json!([[15, 3, 15, 3]]))])),
            ]),
        ),
    )
    .await;
    let (_, seen) = send(reqwest::Method::GET, one.clone(), None).await;
    let o = &seen["data"]["observed"];
    assert_eq!(
        (o["state"].as_str(), o["commit"].as_str(), o["matched"].as_str(), o["first_release"].as_str()),
        (Some("observed"), Some(sha("fx").as_str()), Some("merge_commit_sha"), Some(R3))
    );
    // Observed, but no release was reported for the attempt yet: its stage does not move by itself.
    assert_eq!(
        (o["reported_release"].clone(), o["reported_release_confirmed"].clone(), seen["data"]["stage"].as_str()),
        (Value::Null, Value::Null, Some("merged_awaiting_release"))
    );
    assert!(o["statement"].as_str().unwrap().starts_with(&format!("Observed: the build of release {R3} listed commit")));
    assert_eq!(h.get(&format!("/issues/{issue}")).await["data"]["state"], "new");

    // The reporter names the release: now the claim and the observation agree.
    let (status, released) = send(reqwest::Method::PATCH, one.clone(), Some(json!({ "state": "merged", "release": R3 }))).await;
    assert_eq!(status, 200, "{released}");
    assert_eq!(
        (released["data"]["observed"]["reported_release_confirmed"].as_bool(), released["data"]["stage"].as_str()),
        (Some(true), Some("awaiting_traffic"))
    );
    let verification = h.get(&format!("/issues/{issue}/fix-verification")).await;
    let v = &verification["data"];
    assert_eq!((v["state"].as_str(), v["fix_release"].as_str(), v["fix_release_basis"].as_str()), (Some("awaiting_traffic"), Some(R3), Some("observed")));
    assert_eq!((v["fix_attempt"]["observed"]["state"].as_str(), v["fix_attempt"]["observed"]["first_release"].as_str()), (Some("observed"), Some(R3)));
    assert!(verification["evidence_refs"].as_array().unwrap().contains(&json!(format!("commit:{}", sha("fx")))));
    // The issue detail and the handoff show the same.
    let detail = h.get(&format!("/issues/{issue}")).await;
    assert_eq!(
        (detail["data"]["fix_verification"]["fix_release_basis"].as_str(), detail["data"]["fix_attempts"][0]["observed"]["state"].as_str()),
        (Some("observed"), Some("observed"))
    );
    let doc = h.get(&format!("/issues/{issue}/handoff")).await;
    assert_eq!(doc["data"]["fix_attempts"][0]["observed"]["first_release"], R3);

    // A fix reported for a release whose build does not list the commit stays a statement.
    let (_, other) = send(reqwest::Method::POST, format!("/issues/{issue}/fix-attempts"), Some(json!({ "commit_sha": sha("c7") }))).await;
    assert_eq!((other["data"]["observed"]["state"].as_str(), other["data"]["observed"]["first_release"].as_str()), (Some("observed"), Some(R3)));
    let (_, unseen) = send(reqwest::Method::POST, format!("/issues/{issue}/fix-attempts"), Some(json!({ "commit_sha": "0123456789abcdef" }))).await;
    assert_eq!(unseen["data"]["observed"]["state"], "not_observed");
    let (_, no_commit) =
        send(reqwest::Method::POST, format!("/issues/{issue}/fix-attempts"), Some(json!({ "pr_url": "https://github.com/acme/app/pull/13" }))).await;
    assert_eq!(no_commit["data"]["observed"]["state"], "not_observable");
}

#[tokio::test]
async fn uploads_are_authorized_idempotent_bounded_and_tenant_isolated() {
    let h = start().await;
    let body = upload_body(
        "c2",
        Some("c0"),
        json!([
            commit("c2", "c1", "Second", json!([file("src/offer.ts", json!([[16, 1, 16, 1]]))])),
            commit("c1", "c0", "First", json!([file("src/app.ts", json!([[4, 1, 4, 1]]))])),
        ]),
    );

    // --- credentials: an upload (or admin) key, like artifact uploads ---
    for (key, status) in [(h.a.ingest_key.as_str(), 403), (h.a.read_key.as_str(), 403), ("argus_up_not-a-key", 401)] {
        assert_eq!(post_commits(&h, key, R2, &body).await.0, status);
    }
    let res = h.http.post(h.url(&format!("/v1/releases/{R2}/commits"))).json(&body).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 401);
    assert_eq!(h.count("SELECT count(*) FROM release_commit_sets").await, 0);

    // --- the build asks first: nothing recorded, no earlier build ---
    let status_url = format!("/v1/releases/{R2}/commits");
    let (status, before) = h.get_as(&h.a.upload_key, &status_url).await;
    assert_eq!((status, before["recorded"].clone(), before["previous"].clone()), (200, Value::Null, json!([])));
    assert_eq!(before["limits"]["max_commits"], 500);
    assert_eq!(h.get_as(&h.a.read_key, &status_url).await.0, 403);

    // --- idempotent: the same upload again changes nothing ---
    let (status, first) = post_commits(&h, &h.a.upload_key, R2, &body).await;
    assert_eq!((status, first["status"].as_str(), first["received"]["new_to_project"].as_i64()), (201, Some("recorded"), Some(2)), "{first}");
    let (status, again) = post_commits(&h, &h.a.upload_key, R2, &body).await;
    assert_eq!((status, again["status"].as_str(), again["received"]["new_to_project"].as_i64()), (200, Some("already_recorded"), Some(0)), "{again}");
    assert_eq!(
        (
            h.count("SELECT count(*) FROM release_commit_sets").await,
            h.count("SELECT count(*) FROM repo_commits").await,
            h.count("SELECT count(*) FROM release_commits").await
        ),
        (1, 2, 2)
    );
    // One release is one commit: the same name from another commit is a conflict, and nothing is written.
    let other = upload_body("c3", Some("c0"), json!([commit("c3", "c0", "Other", json!([]))]));
    let (status, conflict) = post_commits(&h, &h.a.upload_key, R2, &other).await;
    assert_eq!((status, conflict["error"]["code"].as_str()), (409, Some("release_commits_conflict")), "{conflict}");
    assert_eq!(h.count("SELECT count(*) FROM repo_commits").await, 2);
    // A later build is told what earlier builds came from, newest first.
    post_commits(&h, &h.a.upload_key, R3, &upload_body("c3", Some("c2"), json!([commit("c3", "c2", "Third", json!([]))]))).await;
    let (_, later) = h.get_as(&h.a.upload_key, "/v1/releases/web@2.0.0/commits?platform=web").await;
    assert_eq!(later["previous"].as_array().unwrap().iter().map(|p| p["release"].as_str().unwrap()).collect::<Vec<_>>(), [R3, R2]);
    assert_eq!(
        (later["previous"][0]["head_sha"].as_str(), h.get_as(&h.a.upload_key, "/v1/releases/x/commits?platform=ios").await.1["previous"].clone()),
        (Some(sha("c3").as_str()), json!([]))
    );
    let (_, recorded) = h.get_as(&h.a.upload_key, &status_url).await;
    assert_eq!((recorded["recorded"]["head_sha"].as_str(), recorded["recorded"]["range"]["complete"].as_bool()), (Some(sha("c2").as_str()), Some(true)));

    // --- validated and bounded: refused whole, never cut silently ---
    let with = |patch: Value| {
        let mut b = body.clone();
        for (k, v) in patch.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    let many: Vec<Value> = (0..501).map(|n| json!({ "sha": format!("{n:040x}"), "subject": "s" })).collect();
    let big_files: Vec<Value> = (0..501).map(|n| json!({ "path": format!("f{n}.ts"), "change": "added" })).collect();
    for (bad, why) in [
        (with(json!({ "schema_version": 2 })), "schema_version"),
        (with(json!({ "head_sha": "c2" })), "full commit id"),
        (with(json!({ "identity": "everything" })), "identity"),
        (with(json!({ "head_sha": format!("{:040x}", 0), "base_sha": null, "commits": many })), "501 commits"),
        (with(json!({ "commits": [{ "sha": sha("c2"), "parents": [sha("c0")], "files": big_files }] })), "501 files"),
        (
            with(json!({ "commits": [{ "sha": sha("c2"), "parents": [sha("c0")], "files": [{ "path": "../../etc/passwd", "change": "modified" }] }] })),
            "repository-relative",
        ),
        // There is no field for file contents or patches.
        (
            with(
                json!({ "commits": [{ "sha": sha("c2"), "parents": [sha("c0")], "files": [{ "path": "a.ts", "change": "modified", "content": "secret" }] }] }),
            ),
            "unknown field",
        ),
        (with(json!({ "commits": [{ "sha": sha("c2"), "parents": [sha("c0")], "patch": "@@ -1 +1 @@" }] })), "unknown field"),
        (json!("not an object"), "invalid type"),
    ] {
        let (status, answer) = post_commits(&h, &h.a.upload_key, "web@bad", &bad).await;
        assert_eq!((status, answer["error"]["code"].as_str()), (400, Some("invalid_commits")), "{why}: {answer}");
        assert!(answer["error"]["message"].as_str().unwrap().contains(why), "{why}: {answer}");
    }
    // Over the body limit: refused before it is parsed.
    let huge = with(json!({ "commits": [{ "sha": sha("c2"), "parents": [sha("c0")], "subject": "x", "body": "y".repeat(4 * 1024 * 1024) }] }));
    assert_eq!(post_commits(&h, &h.a.upload_key, "web@bad", &huge).await.0, 413);
    let long_release = "r".repeat(201);
    assert_eq!(post_commits(&h, &h.a.upload_key, &long_release, &body).await.1["error"]["code"], "invalid_release");
    assert_eq!(h.count("SELECT count(*) FROM release_commit_sets WHERE release = 'web@bad'").await, 0);

    // --- tenant isolation: the same release name and commit ids in another tenant are another world ---
    let b: Tenant = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    let (status, theirs) = h.get_as(&b.upload_key, &status_url).await;
    assert_eq!((status, theirs["recorded"].clone(), theirs["previous"].clone()), (200, Value::Null, json!([])));
    let (status, mine) = post_commits(&h, &b.upload_key, R2, &other).await;
    assert_eq!(
        (status, mine["status"].as_str(), mine["head_sha"].as_str()),
        (201, Some("recorded"), Some(sha("c3").as_str())),
        "no conflict with tenant A's {R2}: {mine}"
    );
    let (_, list_b) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/releases/{R2}/commits")).await;
    assert_eq!(list_b["data"]["commit_list"].as_array().unwrap().iter().map(|c| c["subject"].as_str().unwrap()).collect::<Vec<_>>(), ["Other"]);
    assert_eq!(h.get(&format!("/releases/{R2}/commits")).await["data"]["head_sha"], sha("c2"));
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/{}/releases/{R2}/commits", h.a.project_id)).await.0, 404);
    // Row level security, not only the query: tenant B's connection sees its own rows.
    let rows: i64 = {
        let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
        sqlx::Row::get(&sqlx::query("SELECT count(*) FROM repo_commits").fetch_one(&mut *tx).await.unwrap(), 0)
    };
    assert_eq!((rows, h.count("SELECT count(*) FROM repo_commits").await), (1, 3));

    // An issue of tenant A is invisible to tenant B on this surface too.
    let issue = regression(&h, 0, 2, 1).await;
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits")).await.0, 404);
    assert_eq!(h.get_as(&h.a.ingest_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits")).await.0, 403);
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/suspect-commits")).await.0, 200);
}

#[tokio::test]
async fn commit_data_is_retained_as_long_as_its_release() {
    let h = start().await;
    let body = |head: &str| upload_body(head, None, json!([commit(head, "root", "Work", json!([]))]));
    upload_commits(&h, R1, &body("c1")).await;
    upload_commits(&h, R2, &body("c2")).await;
    // R2 has reported events (a rollup row exists); R1 never did.
    sessions(&h, R2, 1).await;
    h.drain().await;
    let retention = argus_storage_postgres::maintenance::Retention::default();
    let now = chrono::Utc::now();
    // Fresh uploads stay, even for a release that has not reported yet.
    h.db.retention_tenant(h.a.tenant_id, retention, now).await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM release_commit_sets").await, 2);
    // Past the aggregate retention the rollups of R2 are gone, and with them the commit data of
    // both releases — and the commits no release lists any more.
    h.db.retention_tenant(h.a.tenant_id, retention, now + chrono::Duration::days(retention.aggregate_days + 1)).await.unwrap();
    assert_eq!((h.count("SELECT count(*) FROM release_commit_sets").await, h.count("SELECT count(*) FROM repo_commits").await), (0, 0));
    assert_eq!(h.count("SELECT count(*) FROM release_commits").await, 0);
}

/// P4 G14: the uploads of four generated repositories (packages/build-tools/test/commit-scenarios
/// .test.ts → fixtures/commits): a large range cut by the build's commit bound, a shallow CI
/// clone, a monorepo built from apps/web, and a first build without history. The failing build
/// is the source-map fixture (validateOffer throws at src/offer.ts:16); the cause is the commit
/// "Lower the offer limit to 1000". Every degraded answer must say what is missing, and the
/// complete one must find the cause.
#[tokio::test]
async fn generated_repositories_say_what_their_commit_data_is_missing() {
    for scenario in ["large", "shallow", "monorepo", "missing-history"] {
        let fixture: Value = serde_json::from_slice(&std::fs::read(fixtures().join(format!("commits/{scenario}.json"))).unwrap()).unwrap();
        let h = start().await;
        upload_source_maps(&h).await;
        let with_target = |mut p: Value| {
            p["platform"] = json!("web");
            p["environment"] = json!("production");
            p
        };
        upload_commits(&h, R1, &with_target(fixture["base"].clone())).await;
        upload_commits(&h, R2, &with_target(fixture["head"].clone())).await;
        let issue = regression(&h, 10, 10, 4).await;
        let answer = suspects(&h, &issue).await;
        let d = &answer["data"];
        let warnings = answer["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
        let cause = fixture["head"]["commits"].as_array().unwrap().iter().find(|c| c["subject"] == "Lower the offer limit to 1000").map(|c| c["sha"].clone());
        let top = d["suspects"][0].clone();
        match scenario {
            "large" => {
                assert_eq!(d["range"]["complete"], false, "{answer:#}");
                assert!(warnings.contains("INCOMPLETE") && warnings.contains("its commit limit was reached"), "{scenario}: {warnings}");
                assert!(cause.is_none(), "the cause is outside what the build sent");
                assert!(d["summary"].as_str().unwrap().contains("incomplete range"), "{scenario}: {}", d["summary"]);
            }
            "shallow" => {
                assert_eq!(d["range"]["complete"], false);
                assert!(warnings.contains("ran in a shallow clone") && warnings.contains("fetch-depth: 0"), "{scenario}: {warnings}");
                assert!(warnings.contains("could not send a diff"), "{scenario}: the commit at the clone's edge has no diff: {warnings}");
            }
            "monorepo" => {
                assert_eq!(d["range"]["complete"], true, "{answer:#}");
                // It changed the `if` on line 15, inside validateOffer (lines 14-18), not line 16 itself.
                assert_eq!(
                    (top["sha"].clone(), top["strength"].as_str(), top["function_basis"].as_str()),
                    (cause.clone().unwrap(), Some("function_overlap"), Some("function_extent")),
                    "{answer:#}"
                );
                assert_eq!(
                    (top["evidence"][0]["path_match"].as_str(), top["evidence"][0]["file"].as_str()),
                    (Some("path_prefix"), Some("apps/web/src/offer.ts"))
                );
            }
            "missing-history" => {
                assert_eq!(d["range"]["complete"], false);
                assert!(warnings.contains("knew no earlier build"), "{scenario}: {warnings}");
                // The cause is in the lookback, so it is found — and the answer still says the
                // list is not the range between the releases.
                // It changed the `if` on line 15, inside validateOffer (lines 14-18), not line 16 itself.
                assert_eq!(
                    (top["sha"].clone(), top["strength"].as_str(), top["function_basis"].as_str()),
                    (cause.clone().unwrap(), Some("function_overlap"), Some("function_extent")),
                    "{answer:#}"
                );
            }
            _ => unreachable!(),
        }
    }
}
