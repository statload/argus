//! `argus selftest` — proves a running installation works end to end, through the same public
//! URL the applications use: TLS (the certificate is verified against the system roots), dashboard
//! login, artifact upload, ingest, the worker processing the event and resolving its stack through
//! the uploaded source map, and subject deletion.
//!
//! It runs in a project of its own (the installer bootstraps `argus-selftest`), so nothing it
//! writes ends up in an application's issues. By default it deletes its own subject afterwards,
//! which leaves one completed deletion request and a tombstone per run — the same records a real
//! deletion leaves, and what a restore must carry over.

use anyhow::{Context, bail};
use clap::Args;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::client;

/// The minified bundle and source map of `fixtures/js` (copied: the image build only sees
/// `crates/`). Node threw at these coordinates; the map resolves them to `src/offer.ts:16`.
const BUNDLE: &[u8] = include_bytes!("../selftest/app.min.js");
const MAP: &[u8] = include_bytes!("../selftest/app.min.js.map");
const BUNDLE_URL: &str = "https://selftest.invalid/assets/app.min.js";
const RELEASE: &str = "argus-selftest@1";

#[derive(Args)]
pub struct SelftestArgs {
    /// Public base URL of the installation (what applications send to).
    #[arg(long, env = "ARGUS_PUBLIC_URL")]
    url: String,
    /// Keys of the selftest project as `argus bootstrap --json` prints them; `-` reads stdin.
    #[arg(long, default_value = "-")]
    keys: PathBuf,
    /// Also log in to the dashboard as this user (password from ARGUS_ADMIN_PASSWORD).
    #[arg(long, env = "ARGUS_ADMIN_EMAIL")]
    admin_email: Option<String>,
    /// How long to wait for the worker, per step.
    #[arg(long, default_value_t = 120)]
    timeout_secs: u64,
    /// Keep the event and its subject (no deletion) and print their ids: for backup tests.
    #[arg(long)]
    keep: bool,
    /// After a restore: this event must exist and be resolved.
    #[arg(long)]
    check_event: Option<String>,
    /// After a restore: a new event that names this (restored) artifact set must resolve through
    /// it, without uploading anything.
    #[arg(long)]
    check_set: Option<String>,
    /// After a restore: events of this deleted subject must still be refused.
    #[arg(long)]
    check_deleted_subject: Option<String>,
}

struct Keys {
    project: String,
    ingest: String,
    upload: String,
    read: String,
    admin: String,
}

fn read_keys(path: &PathBuf) -> anyhow::Result<Keys> {
    let mut text = String::new();
    if path.as_os_str() == "-" {
        std::io::stdin().read_to_string(&mut text).context("reading keys from stdin")?;
    } else {
        text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    }
    // `bootstrap --json` may be preceded by log lines: the document is the last JSON line.
    let doc: Value = text
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok().filter(Value::is_object))
        .context("no bootstrap JSON in the keys input")?;
    let get = |k: &str| doc[k].as_str().map(str::to_string).with_context(|| format!("keys input has no {k}"));
    Ok(Keys { project: get("project")?, ingest: get("ingest_key")?, upload: get("upload_key")?, read: get("read_key")?, admin: get("admin_key")? })
}

fn sha256(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// A JS error whose frames are the real coordinates Node printed for the minified fixture.
fn error_event(event_id: Uuid, set: &str, subject: &str) -> Value {
    let frame = |function: &str, column: u32| json!({ "function": function, "file": BUNDLE_URL, "line": 1, "column": column });
    json!({
        "event_id": event_id, "kind": "error", "occurred_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "session_id": Uuid::now_v7(), "sequence": 1, "subject_id": subject, "release": RELEASE, "platform": "web",
        "environment": "selftest", "artifact_set_id": set,
        "exception": { "handled": false, "mechanism": "onerror", "values": [{
            "type": "OfferLimitError", "message": "argus selftest",
            "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431)] }
        }]}
    })
}

fn manifest(set: &str) -> Value {
    json!({
        "schema_version": 1, "artifact_set_id": set, "platform": "web", "release": RELEASE,
        "files": [
            { "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": sha256(MAP), "size": MAP.len() },
            { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": sha256(BUNDLE), "size": BUNDLE.len() }
        ]
    })
}

/// The first frame must be the original throw site, resolved through the uploaded map.
pub(crate) fn resolved_frame(event: &Value) -> Result<String, String> {
    let status = event["symbolication_status"].as_str().unwrap_or("");
    let f = &event["derived"]["exceptions"][0]["frames"][0];
    let at = format!("{}:{}", f["file"].as_str().unwrap_or("?"), f["line"].as_u64().unwrap_or(0));
    if status == "symbolicated" && at == "src/offer.ts:16" && f["function"] == "validateOffer" {
        Ok(at)
    } else {
        Err(format!("symbolication_status {status:?}, first frame {at}"))
    }
}

struct Run {
    url: String,
    keys: Keys,
    http: reqwest::Client,
    timeout: Duration,
    failed: bool,
}

impl Run {
    fn report(&mut self, name: &str, result: Result<String, String>) -> bool {
        match result {
            Ok(msg) => {
                println!("ok    {name}: {msg}");
                true
            }
            Err(msg) => {
                self.failed = true;
                println!("FAIL  {name}: {msg}");
                false
            }
        }
    }

    fn api(&self, path: &str) -> String {
        client::join(&self.url, &format!("/api/v1/projects/{}{path}", self.keys.project))
    }

    async fn ingest(&self, event: Value) -> anyhow::Result<Value> {
        let batch = json!({ "schema_version": 1, "batch_id": Uuid::now_v7(), "sdk": {"name": "argus-selftest", "version": env!("CARGO_PKG_VERSION")}, "events": [event] });
        let res = self.http.post(client::join(&self.url, "/v1/events")).bearer_auth(&self.keys.ingest).json(&batch).send().await?;
        let body = client::into_json(res).await?;
        Ok(body["results"][0].clone())
    }

    /// Polls the event until the worker has processed it and `done` accepts it.
    async fn wait_event(&self, id: &str, done: impl Fn(Option<&Value>) -> bool) -> anyhow::Result<Option<Value>> {
        let start = Instant::now();
        loop {
            let res = self.http.get(self.api(&format!("/events/{id}"))).bearer_auth(&self.keys.read).send().await?;
            let event = if res.status() == reqwest::StatusCode::NOT_FOUND { None } else { Some(client::into_json(res).await?["data"].clone()) };
            // On timeout the last state is returned; the caller says what was missing.
            if done(event.as_ref()) || start.elapsed() > self.timeout {
                return Ok(event);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn send_and_resolve(&mut self, name: &str, set: &str, subject: &str) -> anyhow::Result<Option<String>> {
        let id = Uuid::now_v7();
        let ack = self.ingest(error_event(id, set, subject)).await?;
        if !self.report(&format!("{name} ingest"), if ack["status"] == "accepted" { Ok(format!("event {id} accepted")) } else { Err(format!("ack {ack}")) }) {
            return Ok(None);
        }
        let start = Instant::now();
        let event = self.wait_event(&id.to_string(), |e| e.is_some_and(|e| e["processed"] == true && resolved_frame(e).is_ok())).await?;
        let verdict = match &event {
            None => Err("event not found".into()),
            Some(e) if e["processed"] != true => Err(format!("not processed after {}s: is the worker running?", self.timeout.as_secs())),
            Some(e) => resolved_frame(e).map(|at| format!("processed by the worker and resolved to {at} in {:.1}s", start.elapsed().as_secs_f64())),
        };
        Ok(self.report(&format!("{name} worker + artifact resolution"), verdict).then(|| id.to_string()))
    }

    async fn delete_subject(&mut self, subject: &str, event_id: &str) -> anyhow::Result<()> {
        let res = self.http.post(self.api("/subjects/delete")).bearer_auth(&self.keys.admin).json(&json!({ "subject_id": subject })).send().await?;
        let body = client::into_json(res).await?;
        let start = Instant::now();
        let gone = self.wait_event(event_id, |e| e.is_none()).await?.is_none();
        self.report(
            "subject deletion",
            if gone {
                Ok(format!(
                    "{subject}: request {} completed, event removed in {:.1}s",
                    body["data"]["request_id"].as_str().unwrap_or("?"),
                    start.elapsed().as_secs_f64()
                ))
            } else {
                Err(format!("event still present after {}s", self.timeout.as_secs()))
            },
        );
        let late = self.ingest(error_event(Uuid::now_v7(), "none", subject)).await?;
        self.report("deleted subject stays deleted", refused(&late));
        Ok(())
    }
}

fn refused(ack: &Value) -> Result<String, String> {
    if ack["status"] == "rejected" && ack["reason"] == "subject_deleted" {
        Ok("new events are refused (subject_deleted)".into())
    } else {
        Err(format!("ack {ack}"))
    }
}

pub async fn run(args: SelftestArgs) -> anyhow::Result<()> {
    let keys = read_keys(&args.keys)?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(60)).connect_timeout(Duration::from_secs(10)).build()?;
    let mut run = Run { url: args.url.trim_end_matches('/').to_string(), keys, http, timeout: Duration::from_secs(args.timeout_secs), failed: false };

    // TLS + reachability. A certificate the system roots do not accept fails here.
    let health = run.http.get(client::join(&run.url, "/health")).send().await;
    let ok = run.report(
        "https + health",
        match health {
            Ok(r) if r.status().is_success() => Ok(format!("{} answered {}", run.url, r.status().as_u16())),
            Ok(r) => Err(format!("{} answered {}", run.url, r.status().as_u16())),
            Err(e) => Err(format!("{}: {}", run.url, error_chain(&e))),
        },
    );
    if !ok {
        bail!("selftest failed");
    }

    if let Some(email) = &args.admin_email {
        let password = std::env::var("ARGUS_ADMIN_PASSWORD").context("ARGUS_ADMIN_PASSWORD is not set")?;
        let res = run.http.post(client::join(&run.url, "/api/v1/auth/login")).json(&json!({ "email": email, "password": password })).send().await?;
        let cookie = res.headers().get(reqwest::header::SET_COOKIE).and_then(|v| v.to_str().ok()).and_then(|v| v.split(';').next()).map(str::to_string);
        let status = res.status();
        let verdict = match cookie {
            Some(cookie) if status.is_success() => {
                let me = run.http.get(client::join(&run.url, "/api/v1/auth/me")).header(reqwest::header::COOKIE, cookie).send().await?;
                let me = client::into_json(me).await?;
                if me["kind"] == "user" { Ok(format!("{email} logged in, session accepted")) } else { Err(format!("session not accepted: {me}")) }
            }
            _ => Err(format!("login answered {}", status.as_u16())),
        };
        run.report("dashboard login", verdict);
    }

    if let Some(id) = &args.check_event {
        let event = run.wait_event(id, |e| e.is_some_and(|e| e["processed"] == true)).await?;
        let verdict = match &event {
            None => Err(format!("event {id} not found")),
            Some(e) => resolved_frame(e).map(|at| format!("event {id} present, resolved to {at}")),
        };
        run.report("restored event", verdict);
    }
    if let Some(subject) = &args.check_deleted_subject {
        let ack = run.ingest(error_event(Uuid::now_v7(), "none", subject)).await?;
        run.report("restored deletion", refused(&ack));
    }

    let subject = format!("argus-selftest-{}", Uuid::now_v7().simple());
    let set = match &args.check_set {
        Some(set) => {
            let status = client::get_json(&run.url, &run.keys.upload, &format!("/v1/artifact-sets/{set}"), &[]).await;
            run.report(
                "restored artifact set",
                match status {
                    Ok(s) if s["status"] == "ready" => Ok(format!("{set} ready")),
                    Ok(s) => Err(format!("{set}: {}", s["status"])),
                    Err(e) => Err(e.to_string()),
                },
            );
            set.clone()
        }
        None => {
            let set = format!("selftest-{}", Uuid::now_v7().simple());
            let res = run.http.post(client::join(&run.url, "/v1/artifact-sets")).bearer_auth(&run.keys.upload).json(&manifest(&set)).send().await?;
            client::into_json(res).await.context("creating the artifact set")?;
            for (name, bytes) in [("map", MAP), ("bundle", BUNDLE)] {
                let res = run
                    .http
                    .put(client::join(&run.url, &format!("/v1/artifact-sets/{set}/files/{}", sha256(bytes))))
                    .bearer_auth(&run.keys.upload)
                    .header("content-type", "application/octet-stream")
                    .body(bytes.to_vec())
                    .send()
                    .await?;
                client::into_json(res).await.with_context(|| format!("uploading the {name}"))?;
            }
            let res = run.http.post(client::join(&run.url, &format!("/v1/artifact-sets/{set}/finalize"))).bearer_auth(&run.keys.upload).send().await?;
            let done = client::into_json(res).await?;
            run.report(
                "artifact upload",
                if done["status"] == "ready" { Ok(format!("set {set} ready")) } else { Err(format!("set {set}: {}", done["status"])) },
            );
            set
        }
    };

    let label = if args.check_set.is_some() { "restored artifact" } else { "event" };
    if let Some(event_id) = run.send_and_resolve(label, &set, &subject).await? {
        if args.keep {
            println!("kept  event={event_id} set={set} subject={subject}");
        } else {
            run.delete_subject(&subject, &event_id).await?;
        }
    }

    if run.failed {
        bail!("selftest failed");
    }
    println!("selftest ok");
    Ok(())
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_fixture_is_the_one_the_symbolication_tests_use() {
        let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/js/dist");
        assert_eq!(std::fs::read(dist.join("app.min.js")).unwrap(), BUNDLE);
        assert_eq!(std::fs::read(dist.join("app.min.js.map")).unwrap(), MAP);
    }

    #[test]
    fn only_the_original_throw_site_counts_as_resolved() {
        let ev = |status: &str, file: &str, line: u64| json!({ "symbolication_status": status, "derived": { "exceptions": [{ "frames": [{ "file": file, "line": line, "function": "validateOffer" }] }] } });
        assert_eq!(resolved_frame(&ev("symbolicated", "src/offer.ts", 16)), Ok("src/offer.ts:16".into()));
        assert!(resolved_frame(&ev("missing_artifact", "src/offer.ts", 16)).is_err());
        assert!(resolved_frame(&ev("symbolicated", "src/offer.ts", 15)).is_err());
        assert!(resolved_frame(&json!({})).is_err());
    }

    #[test]
    fn keys_are_read_from_the_last_json_line() {
        let dir = std::env::temp_dir().join(format!("argus-selftest-{}", Uuid::new_v4()));
        let doc = json!({ "project": "argus-selftest", "ingest_key": "i", "upload_key": "u", "read_key": "r", "admin_key": "a" });
        std::fs::write(&dir, format!("some log line\n{doc}\n")).unwrap();
        let keys = read_keys(&dir).unwrap();
        std::fs::remove_file(&dir).unwrap();
        assert_eq!((keys.project.as_str(), keys.ingest.as_str(), keys.admin.as_str()), ("argus-selftest", "i", "a"));
    }
}
