//! `argus repro tests` and `argus repro run` (docs/adr/0040): fetch the tests Argus generated for an
//! issue, run the browser reproduction in a fresh, sandboxed Chromium against a given base URL, and
//! report what it observed. Argus decides the verdict — the run's failure grouped exactly as an
//! occurrence — and only `reproduced` is a reproduction.
//!
//! The browser is driven by Playwright resolved from the app's project (`--project-dir`), so the
//! run uses the app's own Playwright version; the generated files and a small harness are written
//! to a work directory. Nothing recorded is evaluated: the generated module holds it as data.

use anyhow::{Context, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::client;

pub const HARNESS: &str = include_str!("repro_harness.mjs");
const HARNESS_FILE: &str = "argus-repro-harness.mjs";
const CONFIG_FILE: &str = "argus-repro.config.json";

pub struct RunArgs {
    pub url: String,
    pub key: String,
    pub project: String,
    pub base_url: Option<String>,
    pub config: Option<PathBuf>,
    pub project_dir: PathBuf,
    pub out: Option<PathBuf>,
    pub browser: Option<String>,
    pub node: String,
    pub timeout: Duration,
    pub verify_fix: bool,
    pub fix_attempt: Option<String>,
    pub release: Option<String>,
    pub artifact_set: Option<String>,
    pub commit: Option<String>,
    /// Generate from this failing session of the issue (default: the one the recipe picks).
    pub session: Option<String>,
}

/// A generated file name: one path segment of plain characters (the server's names are fixed).
fn safe_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 120 && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Writes the generated files into `dir`; returns the steps module and the test digest.
pub fn write_files(dir: &Path, generated: &Value) -> anyhow::Result<(Option<PathBuf>, Option<String>)> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut steps = None;
    for f in generated["files"].as_array().into_iter().flatten() {
        let (Some(name), Some(text)) = (f["path"].as_str(), f["text"].as_str()) else { continue };
        if !safe_name(name) {
            bail!("refusing a generated file name that is not a plain file name: {name:?}");
        }
        std::fs::write(dir.join(name), text).with_context(|| format!("writing {name}"))?;
        if f["role"] == "steps" {
            steps = Some(dir.join(name));
        }
    }
    Ok((steps, generated["test_sha256"].as_str().map(str::to_string)))
}

pub async fn fetch_tests(url: &str, key: &str, project: &str, issue: &str, session: Option<&str>) -> anyhow::Result<Value> {
    let query: Vec<(&str, String)> = session.map(|s| ("session", s.to_string())).into_iter().collect();
    let v = client::get_json(url, key, &format!("/api/v1/projects/{project}/issues/{issue}/repro/tests"), &query).await?;
    Ok(v["data"].clone())
}

fn read_config(path: Option<&Path>, project_dir: &Path) -> anyhow::Result<Value> {
    let file = match path {
        Some(p) => p.to_path_buf(),
        None => project_dir.join(CONFIG_FILE),
    };
    match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && path.is_none() => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Runs the harness; returns its result document (never fails for what the app did).
async fn run_harness(args: &RunArgs, dir: &Path, steps: &Path, config: &Value) -> anyhow::Result<Value> {
    std::fs::write(dir.join(HARNESS_FILE), HARNESS)?;
    let result_file = dir.join("argus-repro-result.json");
    let _ = std::fs::remove_file(&result_file);
    let mut cmd = tokio::process::Command::new(&args.node);
    cmd.arg(dir.join(HARNESS_FILE)).arg(steps).arg(&result_file);
    cmd.current_dir(&args.project_dir);
    cmd.env("ARGUS_REPRO_PROJECT_DIR", &args.project_dir).env("ARGUS_REPRO_CONFIG_JSON", config.to_string());
    // The Argus key is the CLI's: never part of the child's environment.
    cmd.env_remove("ARGUS_API_KEY");
    if let Some(b) = &args.browser {
        cmd.env("ARGUS_REPRO_BROWSER", b);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| format!("starting {} (Node.js is needed to drive the browser)", args.node))?;
    match tokio::time::timeout(args.timeout, child.wait()).await {
        Ok(status) => {
            status?;
        }
        Err(_) => {
            let _ = child.kill().await;
            return Ok(
                json!({ "result": "error", "blocked": { "reason": "runner", "step": 0, "detail": format!("the run did not finish within {} s", args.timeout.as_secs()) } }),
            );
        }
    }
    match std::fs::read_to_string(&result_file) {
        Ok(text) => Ok(serde_json::from_str(&text)
            .unwrap_or_else(|e| json!({ "result": "error", "blocked": { "reason": "runner", "step": 0, "detail": format!("unreadable result: {e}") } }))),
        Err(_) => {
            Ok(json!({ "result": "error", "blocked": { "reason": "runner", "step": 0, "detail": "the harness wrote no result (see its output above)" } }))
        }
    }
}

/// One run of an issue's browser reproduction; reports it and returns the stored run.
pub async fn run_issue(args: &RunArgs, issue: &str, request_id: Option<&str>, base_override: Option<&str>) -> anyhow::Result<Value> {
    let generated = fetch_tests(&args.url, &args.key, &args.project, issue, args.session.as_deref()).await?;
    if generated["manifest"]["status"] != "generated" {
        bail!("Argus generated no browser test for issue {issue}: {}", generated["manifest"]["reason"].as_str().unwrap_or("no reason given"));
    }
    if generated["manifest"]["layers"][0]["kind"] == "mobile" {
        bail!(
            "issue {issue} failed in a mobile session: Argus generated a Maestro flow (`argus repro tests` / GET …/repro/tests), which this command does not run and Argus does not judge"
        );
    }
    let dir = match &args.out {
        Some(d) => d.clone(),
        None => {
            std::env::temp_dir().join(format!("argus-repro-{}-{}", issue.chars().filter(char::is_ascii_alphanumeric).collect::<String>(), std::process::id()))
        }
    };
    let (steps, digest) = write_files(&dir, &generated)?;
    let steps = steps.context("the generated files have no steps module")?;
    let mut config = read_config(args.config.as_deref(), &args.project_dir)?;
    if let Some(b) = base_override.or(args.base_url.as_deref()) {
        config["baseUrl"] = json!(b);
    }
    let base = config["baseUrl"].as_str().map(str::to_string).or_else(|| generated["manifest"]["base_url"].as_str().map(str::to_string));
    let result = run_harness(args, &dir, &steps, &config).await?;
    let mut body = json!({
        "purpose": if args.verify_fix { "verify_fix" } else { "reproduce" },
        "result": result["result"], "blocked": result["blocked"], "observed": result["observed"], "steps": result["steps"], "unconfirmed": result["unconfirmed"], "ambiguous": result["ambiguous"],
        "runtime_version": result["runtime_version"], "duration_ms": result["duration_ms"], "runner": format!("argus-cli {}", env!("CARGO_PKG_VERSION")),
        "build": { "release": args.release, "artifact_set_id": args.artifact_set, "commit": args.commit },
        "test_sha256": digest, "base_url": base,
    });
    if let Some(id) = request_id {
        body["request_id"] = json!(id);
    }
    if let Some(a) = &args.fix_attempt {
        body["fix_attempt_id"] = json!(a);
    }
    if result["error_message"].is_string() {
        eprintln!("argus repro: the test stopped: {}", result["error_message"].as_str().unwrap_or_default());
    }
    let stored =
        client::send_json(reqwest::Method::POST, &args.url, &args.key, &format!("/api/v1/projects/{}/issues/{issue}/repro/runs", args.project), &body).await?;
    Ok(stored)
}

/// Prints a run's verdict; returns whether it is what the run was for (`reproduced` for a
/// reproduction, `passed` for a fix check).
pub fn print_verdict(stored: &Value, verify_fix: bool) -> bool {
    let run = &stored["data"];
    let status = run["status"].as_str().unwrap_or("?");
    println!("status: {status}");
    if let Some(w) = stored["warnings"].as_array().and_then(|w| w.first()).and_then(Value::as_str) {
        println!("{w}");
    }
    if let Some(why) = run["evidence"]["verdict"]["why"].as_str() {
        println!("why: {why}");
    }
    if run["outcome"]["blocked"].is_object() {
        println!("blocked at step {}: {}", run["outcome"]["blocked"]["step"], run["outcome"]["blocked"]["detail"].as_str().unwrap_or_default());
    }
    for o in run["evidence"]["observed"].as_array().into_iter().flatten() {
        let issue = o["issue_short_id"].as_i64().map(|n| format!("issue #{n}")).unwrap_or_else(|| "no issue".into());
        println!(
            "observed: {} {} ({issue}{})",
            o["error_type"].as_str().unwrap_or("?"),
            o["fingerprint"].as_str().unwrap_or("?"),
            if o["provisional"] == true { ", provisional" } else { "" }
        );
    }
    println!("run: {}", run["id"].as_str().unwrap_or("?"));
    if verify_fix { status == "passed" } else { status == "reproduced" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_file_names_cannot_leave_the_work_directory() {
        for bad in ["../x.mjs", "/etc/passwd", "a/b.mjs", ".hidden", "", "x\\y", "a b"] {
            assert!(!safe_name(bad), "{bad}");
        }
        assert!(safe_name("argus-repro-12.steps.mjs") && safe_name("argus-repro.config.json.example"));
        let dir = std::env::temp_dir().join(format!("argus-repro-names-{}", std::process::id()));
        let bad = json!({ "files": [{ "path": "../escape.mjs", "role": "steps", "text": "x" }] });
        assert!(write_files(&dir, &bad).is_err());
        assert!(!dir.parent().unwrap().join("escape.mjs").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
