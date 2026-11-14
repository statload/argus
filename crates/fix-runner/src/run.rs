//! One run: handoff → isolated worktree → agent → limits → tests → commit → (push, draft pull
//! request) → fix attempt registered in Argus. Every step that can refuse does so before the
//! next one starts, and a run that does not end in a commit leaves no worktree and no branch.

use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::argus::ArgusApi;
use crate::config::{Config, PrMode, SandboxMode};
use crate::exec::{self, Confinement, Outcome, Sandbox};
use crate::paths::{self, Policy, Stats};
use crate::{git, text};

pub const HANDOFF_SCHEMA: &str = "argus.handoff";
pub const HANDOFF_SCHEMA_VERSION: u64 = 1;
pub const RESULT_SCHEMA_VERSION: u64 = 1;
/// The server's limit for an attempt's summary.
const MAX_SUMMARY_CHARS: usize = 4000;

/// Why a run stopped. Each kind has its own exit code (docs/fix-runner.md).
#[derive(Debug)]
pub enum Stop {
    /// A precondition does not hold; nothing was started.
    Refused(String),
    /// The agent failed, timed out or made no change.
    Agent(String),
    /// The change breaks a limit or a safety rule.
    Limits(String),
    Tests(String),
    /// A commit exists on the branch, but pushing, opening the pull request or registering the
    /// attempt did not complete. The branch is kept: the work is not thrown away.
    Publish {
        done: Box<Done>,
        problem: String,
    },
    Internal(String),
}

impl Stop {
    pub fn exit_code(&self) -> i32 {
        match self {
            Stop::Internal(_) => 1,
            Stop::Refused(_) => 3,
            Stop::Agent(_) => 4,
            Stop::Limits(_) => 5,
            Stop::Tests(_) => 6,
            Stop::Publish { .. } => 7,
        }
    }
    pub fn message(&self) -> String {
        match self {
            Stop::Refused(m) => format!("refused: {m}"),
            Stop::Agent(m) => format!("agent: {m}"),
            Stop::Limits(m) => format!("limits: {m}"),
            Stop::Tests(m) => format!("tests: {m}"),
            Stop::Publish { problem, done } => format!("the change is committed on branch {} but was not fully published: {problem}", done.branch),
            Stop::Internal(m) => format!("internal error: {m}"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Done {
    pub issue_id: String,
    pub branch: String,
    pub dry_run: bool,
    pub commit: Option<String>,
    pub stats: Option<Stats>,
    pub pushed: bool,
    pub pr_url: Option<String>,
    pub attempt_id: Option<String>,
}

pub struct Deps<'a, A> {
    pub api: &'a A,
    /// The runner's own executable, used for the sandbox self-test. `None` (library use
    /// without the binary) makes `[sandbox] mode = "os"` refuse to run.
    pub probe_exe: Option<PathBuf>,
}

/// What an agent command writes to `ARGUS_RESULT_FILE`.
#[derive(Debug, Clone, Deserialize)]
pub struct AgentResult {
    pub schema_version: u64,
    /// `changed`, `no_change` or `failed`.
    pub status: String,
    #[serde(default)]
    pub summary: Option<String>,
    /// Name and version of the agent, for the attempt record.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub tests_added: Vec<String>,
}

fn strength_rank(level: &str) -> u8 {
    match level {
        "strong" => 2,
        "partial" => 1,
        _ => 0,
    }
}

/// Checks that what came back is a handoff this runner understands and may act on.
fn accept_handoff(cfg: &Config, handoff: &Value) -> Result<(), String> {
    if handoff["schema"] != HANDOFF_SCHEMA || handoff["schema_version"].as_u64() != Some(HANDOFF_SCHEMA_VERSION) {
        return Err(format!(
            "the server sent a handoff this runner does not understand (schema {}, version {}); this runner reads {HANDOFF_SCHEMA} v{HANDOFF_SCHEMA_VERSION}",
            handoff["schema"], handoff["schema_version"]
        ));
    }
    if handoff["issue"]["id"].as_str().is_none() || handoff["digest"].as_str().is_none_or(|d| d.len() < 8 || !d.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("the handoff carries no issue id or digest".into());
    }
    let level = handoff["strength"]["level"].as_str().unwrap_or("weak");
    if strength_rank(level) < strength_rank(&cfg.limits.min_strength) {
        let reason = handoff["strength"]["reasons"][0].as_str().unwrap_or("no reason given");
        return Err(format!("the handoff is {level} and [limits] min_strength is {}: {reason}", cfg.limits.min_strength));
    }
    if handoff["issue"]["state"] == "resolved" {
        return Err("the issue is already marked resolved".into());
    }
    let waiting = handoff["fix_attempts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| matches!(a["stage"].as_str(), Some("opened" | "merged_awaiting_release" | "awaiting_traffic")));
    if let Some(attempt) = waiting {
        return Err(format!(
            "the issue already has a fix attempt in progress ({}); review or abandon it first",
            text::one_line(attempt["status_line"].as_str().unwrap_or("?"), 200)
        ));
    }
    Ok(())
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// What must be identical before and after the untrusted steps.
#[derive(PartialEq)]
struct Integrity {
    head: (String, String),
    refs: String,
    control: Vec<(String, Vec<u8>)>,
    worktree_link: Vec<u8>,
}

impl Integrity {
    async fn take(repo: &Path, common: &Path, worktree: &Path) -> Result<Integrity, String> {
        Ok(Integrity {
            head: git::head(repo).await?,
            refs: git::refs(repo).await?,
            control: git::control_files(common),
            worktree_link: std::fs::read(worktree.join(".git")).unwrap_or_default(),
        })
    }

    /// The first thing that differs, in words.
    async fn violation(&self, repo: &Path, common: &Path, worktree: &Path) -> Result<Option<String>, String> {
        let now = Integrity::take(repo, common, worktree).await?;
        Ok(if now.worktree_link != self.worktree_link {
            Some("the worktree's link to the repository (.git) was changed".into())
        } else if now.control != self.control {
            Some("the repository's git configuration or hooks were changed".into())
        } else if now.head != self.head {
            Some("HEAD of the main checkout was moved".into())
        } else if now.refs != self.refs {
            Some("a branch or tag was created, moved or deleted".into())
        } else {
            git::dirty_files(repo).await?.first().map(|first| format!("the main checkout was modified ({})", text::one_line(first, 120)))
        })
    }
}

struct Committed {
    commit: String,
    stats: Stats,
    result: AgentResult,
}

struct Workspace<'a> {
    repo: &'a Path,
    run_dir: &'a Path,
    worktree: &'a Path,
    sandbox: &'a Sandbox,
}

fn substitute(argv: &[String], values: &[(&str, &Path)]) -> Vec<String> {
    argv.iter().map(|arg| values.iter().fold(arg.clone(), |acc, (key, path)| acc.replace(&format!("{{{key}}}"), &path.to_string_lossy()))).collect()
}

/// Proves on this machine, for this run, that the sandbox does what the configuration relies
/// on: a write outside the allowed directories fails, a write inside succeeds and — when a step
/// is to run without network — a loopback connection is refused. Flags and profiles are not
/// trusted on the strength of documentation.
async fn sandbox_self_test(ws: &Workspace<'_>, probe: &Path, write: &[PathBuf], deny_network: bool) -> Result<(), String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let address = listener.local_addr().map_err(|e| e.to_string())?.to_string();
    let inside = ws.run_dir.join("tmp").join("sandbox-probe");
    let outside = ws.run_dir.join("sandbox-probe-outside");
    let argv: Vec<String> =
        [probe.to_string_lossy().as_ref(), "sandbox-probe", inside.to_string_lossy().as_ref(), outside.to_string_lossy().as_ref(), &address]
            .iter()
            .map(|s| s.to_string())
            .collect();
    let argv = ws.sandbox.wrap(&argv, &Confinement { write: write.to_vec(), network: !deny_network });
    let log = ws.run_dir.join("sandbox-probe.log");
    let env = exec::child_env(&[], &[]);
    let outcome = exec::run(&exec::Run { argv: &argv, cwd: ws.worktree, env: &env, timeout: Duration::from_secs(30), log: &log })
        .await
        .map_err(|e| format!("cannot start the sandbox ({}): {e}", ws.sandbox.describe()))?;
    let report = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&outside);
    drop(listener);
    let has = |needle: &str| report.lines().any(|l| l.trim() == needle);
    if !outcome.success() || !has("inside=ok") {
        return Err(format!(
            "the sandbox ({}) could not run a program that writes inside the worktree area: {}",
            ws.sandbox.describe(),
            text::one_line(&report, 300)
        ));
    }
    if !has("outside=denied") {
        return Err(format!("the sandbox ({}) did NOT stop a write outside the allowed directories", ws.sandbox.describe()));
    }
    if deny_network && !has("network=denied") {
        return Err(format!("the sandbox ({}) did NOT stop a network connection", ws.sandbox.describe()));
    }
    Ok(())
}

fn commit_message(handoff: &Value, agent: &str) -> String {
    let issue = &handoff["issue"];
    format!(
        "Fix Argus issue #{}: {}\n\nProposed by {} through argus-fix-runner; the project's tests passed.\nNot reviewed by a person yet.\n\nArgus-Issue: {}\nArgus-Handoff: {}",
        issue["short_id"],
        text::one_line(issue["title"].as_str().unwrap_or("untitled"), 60),
        text::one_line(agent, 80),
        issue["id"].as_str().unwrap_or_default(),
        handoff["digest"].as_str().unwrap_or_default()
    )
}

/// The untrusted part of a run, inside the worktree: agent, checks, tests, commit.
/// Writes the generated reproduction (plain file names only) for the agent; returns its directory.
fn write_repro(dir: &Path, repro: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for f in repro["files"].as_array().into_iter().flatten() {
        let (Some(name), Some(text)) = (f["path"].as_str(), f["text"].as_str()) else { continue };
        let plain = !name.is_empty() && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if plain {
            std::fs::write(dir.join(name), text)?;
        }
    }
    Ok(())
}

async fn attempt(cfg: &Config, ws: &Workspace<'_>, probe: Option<&Path>, handoff: &Value, markdown: &str, repro: Option<&Value>) -> Result<Committed, Stop> {
    let internal = |e: std::io::Error| Stop::Internal(e.to_string());
    let (tmp, out) = (ws.run_dir.join("tmp"), ws.run_dir.join("out"));
    std::fs::create_dir_all(&tmp).map_err(internal)?;
    std::fs::create_dir_all(&out).map_err(internal)?;
    let (handoff_file, markdown_file, result_file) = (ws.run_dir.join("handoff.json"), ws.run_dir.join("handoff.md"), out.join("result.json"));
    std::fs::write(&handoff_file, serde_json::to_vec_pretty(handoff).unwrap_or_default()).map_err(internal)?;
    std::fs::write(&markdown_file, markdown).map_err(internal)?;
    // The generated reproduction (a Playwright regression test that fails while the failure
    // recurs), read-only next to the handoff: the agent may copy it into the repository.
    let repro_dir = ws.run_dir.join("repro");
    if let Some(r) = repro {
        write_repro(&repro_dir, r).map_err(internal)?;
    }

    // The handoff is readable but not writable; the result directory and a private temp
    // directory are the only places outside the worktree a confined step may write.
    let mut write = vec![ws.worktree.to_path_buf(), tmp.clone(), out.clone()];
    for extra in &cfg.sandbox.extra_write_paths {
        match expand_home(extra).canonicalize() {
            Ok(path) => write.push(path),
            Err(_) => tracing::warn!(path = %extra, "[sandbox] extra_write_paths entry does not exist; skipped"),
        }
    }
    if *ws.sandbox != Sandbox::Off {
        let probe =
            probe.ok_or_else(|| Stop::Refused("the sandbox self-test needs the argus-fix-runner executable; it is not available in this embedding".into()))?;
        sandbox_self_test(ws, probe, &write, !cfg.agent.network || !cfg.tests.network).await.map_err(Stop::Refused)?;
        tracing::info!(sandbox = %ws.sandbox.describe(), "sandbox self-test passed");
    }

    let common = git::common_dir(ws.repo).await.map_err(Stop::Internal)?;
    let before = Integrity::take(ws.repo, &common, ws.worktree).await.map_err(Stop::Internal)?;
    let issue_id = handoff["issue"]["id"].as_str().unwrap_or_default().to_string();
    let set = |extra: &[(&'static str, String)]| {
        let mut all = vec![
            ("TMPDIR", tmp.to_string_lossy().to_string()),
            ("ARGUS_REPO_DIR", ws.worktree.to_string_lossy().to_string()),
            ("ARGUS_ISSUE_ID", issue_id.clone()),
        ];
        all.extend(extra.iter().cloned());
        all
    };

    // 1. The agent.
    let argv =
        substitute(&cfg.agent.command, &[("handoff", &handoff_file), ("handoff_markdown", &markdown_file), ("repo", ws.worktree), ("result", &result_file)]);
    let env = exec::child_env(
        &cfg.agent.pass_env,
        &set(&[
            ("ARGUS_HANDOFF_FILE", handoff_file.to_string_lossy().to_string()),
            ("ARGUS_HANDOFF_MARKDOWN", markdown_file.to_string_lossy().to_string()),
            ("ARGUS_RESULT_FILE", result_file.to_string_lossy().to_string()),
            ("ARGUS_REPRO_DIR", if repro.is_some() { repro_dir.to_string_lossy().to_string() } else { String::new() }),
        ]),
    );
    let agent_log = ws.run_dir.join("agent.log");
    let confined = ws.sandbox.wrap(&argv, &Confinement { write: write.clone(), network: cfg.agent.network });
    tracing::info!(command = %argv[0], timeout_secs = cfg.agent.timeout_secs, network = cfg.agent.network, "running the agent");
    let outcome = exec::run(&exec::Run { argv: &confined, cwd: ws.worktree, env: &env, timeout: Duration::from_secs(cfg.agent.timeout_secs), log: &agent_log })
        .await
        .map_err(|e| Stop::Agent(format!("cannot start {}: {e}", argv[0])))?;
    let tail = || text::indent(&exec::tail(&agent_log, 20));
    match outcome {
        Outcome::TimedOut => return Err(Stop::Agent(format!("the agent did not finish within {} s and was stopped", cfg.agent.timeout_secs))),
        Outcome::Signalled => return Err(Stop::Agent(format!("the agent was killed by a signal\n{}", tail()))),
        Outcome::Exited(0) => {}
        Outcome::Exited(code) => return Err(Stop::Agent(format!("the agent exited with status {code}\n{}", tail()))),
    }
    let result: AgentResult = match std::fs::read(&result_file) {
        Err(_) => return Err(Stop::Agent(format!("the agent exited 0 but wrote no result to ARGUS_RESULT_FILE\n{}", tail()))),
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| Stop::Agent(format!("the agent's result file is not a valid result: {e}")))?,
    };
    if result.schema_version != RESULT_SCHEMA_VERSION {
        return Err(Stop::Agent(format!("the agent's result has schema_version {}; this runner reads {RESULT_SCHEMA_VERSION}", result.schema_version)));
    }
    let said = text::one_line(result.summary.as_deref().unwrap_or("no summary"), 300);
    match result.status.as_str() {
        "changed" => {}
        "no_change" => return Err(Stop::Agent(format!("the agent made no change: {said}"))),
        "failed" => return Err(Stop::Agent(format!("the agent reported failure: {said}"))),
        other => return Err(Stop::Agent(format!("the agent's result has an unknown status {:?}", text::one_line(other, 40)))),
    }

    // 2. Nothing outside the worktree moved, and the change is within the limits.
    if let Some(what) = before.violation(ws.repo, &common, ws.worktree).await.map_err(Stop::Internal)? {
        return Err(Stop::Limits(format!("{what} while the agent ran; nothing is committed")));
    }
    let (raw, numstat, tree) = git::stage_all(ws.worktree).await.map_err(Stop::Internal)?;
    let changes = paths::parse_changes(&raw, &numstat).map_err(Stop::Limits)?;
    let policy = Policy {
        allowed: &cfg.limits.allowed_paths,
        denied: &cfg.limits.denied_paths,
        max_files: cfg.limits.max_changed_files,
        max_lines: cfg.limits.max_changed_lines,
        allow_binary: cfg.limits.allow_binary,
    };
    let stats = paths::check(&changes, &policy).map_err(|v| Stop::Limits(v.to_string()))?;
    tracing::info!(
        files = stats.files,
        added = stats.lines_added,
        deleted = stats.lines_deleted,
        "change is within the limits\n{}",
        git::staged_diff_stat(ws.worktree).await
    );

    // 3. The project's tests are the gate.
    let test_env = exec::child_env(&cfg.tests.pass_env, &set(&[]));
    let test_log = ws.run_dir.join("tests.log");
    for command in &cfg.tests.commands {
        let shown = command.join(" ");
        tracing::info!(command = %shown, timeout_secs = cfg.tests.timeout_secs, network = cfg.tests.network, "running tests");
        let confined = ws.sandbox.wrap(command, &Confinement { write: write.clone(), network: cfg.tests.network });
        let outcome =
            exec::run(&exec::Run { argv: &confined, cwd: ws.worktree, env: &test_env, timeout: Duration::from_secs(cfg.tests.timeout_secs), log: &test_log })
                .await
                .map_err(|e| Stop::Tests(format!("cannot start `{shown}`: {e}")))?;
        match outcome {
            Outcome::Exited(0) => {}
            Outcome::TimedOut => return Err(Stop::Tests(format!("`{shown}` did not finish within {} s", cfg.tests.timeout_secs))),
            other => return Err(Stop::Tests(format!("`{shown}` failed ({other:?}); nothing is committed\n{}", text::indent(&exec::tail(&test_log, 30))))),
        }
    }

    // 4. Commit exactly the tree that was checked and tested.
    if let Some(what) = before.violation(ws.repo, &common, ws.worktree).await.map_err(Stop::Internal)? {
        return Err(Stop::Limits(format!("{what} while the tests ran; nothing is committed")));
    }
    if git::staged_tree(ws.worktree).await.map_err(Stop::Internal)? != tree {
        return Err(Stop::Limits("the staged change was altered while the tests ran; nothing is committed".into()));
    }
    let agent = result.agent.clone().or_else(|| cfg.agent.name.clone()).unwrap_or_else(|| "a coding agent".into());
    let commit = git::commit(ws.worktree, &commit_message(handoff, &agent)).await.map_err(Stop::Internal)?;
    Ok(Committed { commit, stats, result })
}

fn keep_logs(cfg: &Config, run_dir: &Path, issue_id: &str, branch: &str) {
    let Some(dir) = &cfg.logs.dir else { return };
    let target = dir.join(format!("{}-{}", text::file_name(issue_id), text::file_name(branch)));
    if std::fs::create_dir_all(&target).is_err() {
        tracing::warn!(dir = %target.display(), "cannot create the log directory");
        return;
    }
    for name in ["agent.log", "tests.log"] {
        let _ = std::fs::copy(run_dir.join(name), target.join(name));
    }
    tracing::info!(dir = %target.display(), "agent and test output kept");
}

/// The body of the draft pull request (RFC §18): problem, impact, evidence, change, test result
/// and what remains uncertain. Text that came from the application or the agent is fenced.
fn pr_body(cfg: &Config, handoff: &Value, c: &Committed) -> String {
    let issue = &handoff["issue"];
    let impact = &handoff["evidence"]["impact"];
    let count = |key: &str| format!("{}{}", impact[key]["value"], if impact[key]["bound"] == "exact" { "" } else { "+ (lower bound)" });
    let mut body = format!(
        "> Draft opened by `argus-fix-runner`. The change was written by a coding agent from an Argus handoff. **A person must review it before it is merged.**\n\n## Problem\n\nArgus issue #{} (`{}`), state `{}`, {} occurrence(s).\n\n",
        issue["short_id"],
        issue["id"].as_str().unwrap_or_default(),
        text::one_line(issue["state"].as_str().unwrap_or("?"), 20),
        issue["occurrence_count"]
    );
    body.push_str(&text::fenced(issue["title"].as_str().unwrap_or("untitled")));
    body.push_str(&format!(
        "\n## Impact\n\n- occurrences: {}\n- sessions: {}\n- users (unverified ids): {}\n",
        count("occurrences"),
        count("sessions"),
        count("subjects")
    ));
    body.push_str(&format!(
        "\n## Evidence\n\nHandoff strength: **{}**. Handoff digest `{}`.\n\n",
        text::one_line(handoff["strength"]["level"].as_str().unwrap_or("?"), 10),
        handoff["digest"].as_str().unwrap_or_default()
    ));
    for location in handoff["code"]["locations"].as_array().into_iter().flatten().take(5) {
        let place = format!("{}:{} in {}", location["file"].as_str().unwrap_or("?"), location["line"], location["function"].as_str().unwrap_or("?"));
        body.push_str(&format!(
            "- `{}` ({}, {})\n",
            text::one_line(&place, 200).replace('`', "'"),
            location["role"].as_str().unwrap_or("?"),
            location["resolution"].as_str().unwrap_or("?")
        ));
    }
    body.push_str(&format!(
        "\n## Change\n\n{} file(s), +{} −{} lines. The agent's own summary (unverified):\n\n",
        c.stats.files, c.stats.lines_added, c.stats.lines_deleted
    ));
    body.push_str(&text::fenced(c.result.summary.as_deref().unwrap_or("(none)")));
    body.push_str("\n## Tests\n\nPassed on the runner before the commit:\n\n");
    for command in &cfg.tests.commands {
        body.push_str(&format!("- `{}`\n", command.join(" ").replace('`', "'")));
    }
    body.push_str("\n## Remaining uncertainty\n\n- Passing tests are not proof that the production failure is gone. Argus judges the fix by the traffic of the release that carries it (`awaiting_traffic` → `verified` / `recurred`).\n- The agent read text captured from the application; treat the diff as untrusted until reviewed.\n");
    for unknown in handoff["constraints"]["unknown"].as_array().into_iter().flatten().take(6) {
        body.push_str(&format!("- Not known to Argus: {}\n", text::one_line(unknown.as_str().unwrap_or_default(), 300)));
    }
    body
}

/// Opens the draft pull request with the user's own tool and returns its URL.
async fn open_draft(cfg: &Config, repo: &Path, branch: &str, base: &str, title: &str, body: &str) -> Result<String, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let body_file = dir.path().join("body.md");
    std::fs::write(&body_file, body).map_err(|e| e.to_string())?;
    let program = &cfg.pull_request.command[0];
    let mut command = tokio::process::Command::new(program);
    command
        .args(&cfg.pull_request.command[1..])
        .args(["pr", "create", "--draft", "--base", base, "--head", branch, "--title", title, "--body-file"])
        .arg(&body_file)
        .current_dir(repo)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(180), command.output())
        .await
        .map_err(|_| format!("{program} did not finish in 180 s"))?
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{program} pr create failed: {}", text::one_line(&String::from_utf8_lossy(&output.stderr), 400)));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let url = stdout.lines().rev().map(str::trim).find(|l| l.starts_with("https://") && !l.contains(char::is_whitespace));
    url.map(str::to_string).ok_or_else(|| format!("{program} pr create printed no pull request URL"))
}

/// Runs the whole procedure for one issue. `dry_run` stops after the checks that need neither
/// a worktree nor the agent and says what would be done.
pub async fn run_issue<A: ArgusApi>(cfg: &Config, deps: &Deps<'_, A>, issue: &str, dry_run: bool) -> Result<Done, Stop> {
    let repo = git::toplevel(&cfg.repo.path).await.map_err(Stop::Refused)?;
    let dirty = git::dirty_files(&repo).await.map_err(Stop::Internal)?;
    if let Some(first) = dirty.first() {
        return Err(Stop::Refused(format!(
            "the checkout {} has {} uncommitted or untracked path(s) (first: {}); commit, stash or remove them first",
            repo.display(),
            dirty.len(),
            text::one_line(first, 120)
        )));
    }
    let base = git::commit_of(&repo, &cfg.repo.base).await.map_err(|e| Stop::Refused(format!("[repo] base: {e}")))?;
    let default_branch = match &cfg.repo.default_branch {
        Some(branch) => Some(branch.clone()),
        None => git::remote_default_branch(&repo, &cfg.repo.remote).await,
    };
    if cfg.pull_request.mode != PrMode::None && default_branch.is_none() {
        return Err(Stop::Refused(format!("cannot tell which branch pull requests target on {}: set [repo] default_branch", cfg.repo.remote)));
    }
    let sandbox = match cfg.sandbox.mode {
        SandboxMode::None => {
            tracing::warn!(
                "[sandbox] mode = \"none\": the agent and the tests run UNCONFINED. Network and writes outside the worktree are not prevented, only some of them detected afterwards. Run this inside a disposable container."
            );
            Sandbox::Off
        }
        SandboxMode::Os => Sandbox::detect().map_err(|e| {
            Stop::Refused(format!("[sandbox] mode = \"os\" but {e}; the runner does not run an agent unconfined unless the configuration says mode = \"none\""))
        })?,
    };

    let (handoff, markdown) = deps.api.handoff(issue).await.map_err(Stop::Refused)?;
    accept_handoff(cfg, &handoff).map_err(Stop::Refused)?;
    let issue_id = handoff["issue"]["id"].as_str().unwrap_or_default().to_string();
    let branch =
        format!("{}{}-{}", cfg.repo.branch_prefix, handoff["issue"]["short_id"].as_u64().unwrap_or(0), &handoff["digest"].as_str().unwrap_or_default()[..8]);
    if let Some(why) = git::push_refusal(&branch, &cfg.repo.branch_prefix, default_branch.as_deref()) {
        return Err(Stop::Refused(why));
    }
    if git::branch_exists(&repo, &branch).await {
        return Err(Stop::Refused(format!("branch {branch} already exists: an earlier run on the same handoff left it. Review or delete it first")));
    }

    let mut done = Done { issue_id: issue_id.clone(), branch: branch.clone(), dry_run, ..Default::default() };
    tracing::info!(
        issue = %issue_id, strength = %handoff["strength"]["level"].as_str().unwrap_or("?"), branch = %branch, base = %base, sandbox = %sandbox.describe(),
        agent = %cfg.agent.command.join(" "), tests = %cfg.tests.commands.iter().map(|c| c.join(" ")).collect::<Vec<_>>().join(" && "),
        max_files = cfg.limits.max_changed_files, max_lines = cfg.limits.max_changed_lines, allowed = %cfg.limits.allowed_paths.join(", "),
        publish = ?cfg.pull_request.mode, "plan"
    );
    if dry_run {
        tracing::info!("dry run: no worktree was created, the agent was not started, nothing was pushed or reported");
        return Ok(done);
    }

    let work_base = cfg.repo.work_dir.clone().unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&work_base).map_err(|e| Stop::Internal(format!("{}: {e}", work_base.display())))?;
    let run_tmp = tempfile::Builder::new().prefix("argus-fix-").tempdir_in(&work_base).map_err(|e| Stop::Internal(e.to_string()))?;
    let run_dir = run_tmp.path().canonicalize().map_err(|e| Stop::Internal(e.to_string()))?;
    let worktree = run_dir.join("wt");
    git::worktree_add(&repo, &worktree, &branch, &base).await.map_err(Stop::Internal)?;

    let ws = Workspace { repo: &repo, run_dir: &run_dir, worktree: &worktree, sandbox: &sandbox };
    // Best effort: a runner keeps working against a server without reproduction tests.
    let repro = deps.api.repro_tests(issue).await.unwrap_or_else(|e| {
        tracing::info!(error = %e, "no reproduction tests for the agent");
        None
    });
    let outcome = attempt(cfg, &ws, deps.probe_exe.as_deref(), &handoff, &markdown, repro.as_ref()).await;

    // Whatever happened, the worktree goes; without a commit the branch goes too.
    keep_logs(cfg, &run_dir, &issue_id, &branch);
    let removed = git::worktree_remove(&repo, &worktree).await;
    if outcome.is_err()
        && let Err(e) = git::branch_delete(&repo, &branch).await
    {
        tracing::warn!(error = %e, branch = %branch, "could not delete the branch of the failed run");
    }
    if let Err(e) = &removed {
        tracing::warn!(error = %e, path = %worktree.display(), "could not remove the worktree");
    }
    drop(run_tmp);
    let committed = outcome?;
    done.commit = Some(committed.commit.clone());
    done.stats = Some(committed.stats);
    tracing::info!(commit = %committed.commit, branch = %branch, "committed");

    // Publishing uses the user's own git remote and tools, outside the sandbox.
    let publish = |done: &Done, problem: String| Stop::Publish { done: Box::new(done.clone()), problem };
    if cfg.pull_request.mode != PrMode::None {
        git::push(&repo, &cfg.repo.remote, &branch, &cfg.repo.branch_prefix, default_branch.as_deref()).await.map_err(|e| publish(&done, e))?;
        done.pushed = true;
        tracing::info!(remote = %cfg.repo.remote, branch = %branch, "pushed");
    }
    let mut pr_problem = None;
    if cfg.pull_request.mode == PrMode::Draft {
        let title =
            format!("Fix Argus issue #{}: {}", handoff["issue"]["short_id"], text::one_line(handoff["issue"]["title"].as_str().unwrap_or("untitled"), 80));
        match open_draft(cfg, &repo, &branch, default_branch.as_deref().unwrap_or_default(), &title, &pr_body(cfg, &handoff, &committed)).await {
            Ok(url) => {
                tracing::info!(url = %url, "draft pull request opened");
                done.pr_url = Some(url);
            }
            // The attempt is still registered (commit + branch), so the work is not lost from view.
            Err(e) => pr_problem = Some(format!("the branch is pushed but the draft pull request was not opened: {e}")),
        }
    }

    let agent = committed.result.agent.clone().or_else(|| cfg.agent.name.clone());
    let body = json!({
        "pr_url": done.pr_url, "commit_sha": committed.commit, "branch": branch,
        "agent": agent.map(|a| text::one_line(&a, 200)),
        "summary": committed.result.summary.as_deref().map(|s| text::clip(s, MAX_SUMMARY_CHARS)),
        "handoff_digest": handoff["digest"],
    });
    match deps.api.register_attempt(&issue_id, &body).await {
        Ok(attempt) => {
            done.attempt_id = attempt["id"].as_str().map(str::to_string);
            tracing::info!(attempt = ?done.attempt_id, "fix attempt registered in Argus");
        }
        Err(e) => return Err(publish(&done, format!("{e}. Register it by hand: POST …/issues/{issue_id}/fix-attempts with {body}"))),
    }
    match pr_problem {
        Some(problem) => Err(publish(&done, problem)),
        None => Ok(done),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::parse("[argus]\nurl = \"https://a.example\"\nproject = \"app\"\n[agent]\ncommand = [\"agent\", \"--in\", \"{handoff}\", \"--out={result}\"]\n[limits]\nallowed_paths = [\"src/**\"]\n[tests]\ncommands = [[\"true\"]]\n").unwrap()
    }

    fn handoff(level: &str) -> Value {
        json!({ "schema": "argus.handoff", "schema_version": 1, "digest": "0123456789abcdef", "issue": { "id": "i1", "short_id": 7, "state": "new", "title": "t" },
                "strength": { "level": level, "reasons": ["no resolved frame"] }, "fix_attempts": [] })
    }

    #[test]
    fn only_a_usable_handoff_of_a_known_version_is_acted_on() {
        let cfg = config();
        assert!(accept_handoff(&cfg, &handoff("strong")).is_ok() && accept_handoff(&cfg, &handoff("partial")).is_ok());
        assert!(accept_handoff(&cfg, &handoff("weak")).unwrap_err().contains("the handoff is weak"));
        let mut newer = handoff("strong");
        newer["schema_version"] = json!(2);
        assert!(accept_handoff(&cfg, &newer).unwrap_err().contains("does not understand"));
        let mut resolved = handoff("strong");
        resolved["issue"]["state"] = json!("resolved");
        assert!(accept_handoff(&cfg, &resolved).unwrap_err().contains("already marked resolved"));
        let mut waiting = handoff("strong");
        waiting["fix_attempts"] = json!([{ "stage": "abandoned" }, { "stage": "opened", "status_line": "PR #3 open → not merged yet" }]);
        assert!(accept_handoff(&cfg, &waiting).unwrap_err().contains("PR #3 open"));
        let mut tried = handoff("strong");
        tried["fix_attempts"] = json!([{ "stage": "abandoned" }, { "stage": "recurred" }]);
        assert!(accept_handoff(&cfg, &tried).is_ok());
        let mut no_digest = handoff("strong");
        no_digest["digest"] = json!("../../x");
        assert!(accept_handoff(&cfg, &no_digest).is_err());
    }

    #[test]
    fn placeholders_are_replaced_in_arguments_only() {
        let argv = substitute(&config().agent.command, &[("handoff", Path::new("/run/handoff.json")), ("result", Path::new("/run/out/result.json"))]);
        assert_eq!(argv, ["agent", "--in", "/run/handoff.json", "--out=/run/out/result.json"]);
    }

    #[test]
    fn exit_codes_tell_the_kinds_of_stop_apart() {
        let codes: Vec<i32> = [
            Stop::Internal(String::new()),
            Stop::Refused(String::new()),
            Stop::Agent(String::new()),
            Stop::Limits(String::new()),
            Stop::Tests(String::new()),
            Stop::Publish { done: Box::default(), problem: String::new() },
        ]
        .iter()
        .map(Stop::exit_code)
        .collect();
        assert_eq!(codes, [1, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn the_commit_subject_is_one_bounded_line() {
        let mut h = handoff("strong");
        h["issue"]["title"] = json!("TypeError: boom\n\nSigned-off-by: someone else\n".repeat(5));
        let message = commit_message(&h, "agent\nX-Trailer: 1");
        let subject = message.lines().next().unwrap();
        assert!(subject.starts_with("Fix Argus issue #7: TypeError: boom") && subject.chars().count() < 90);
        assert!(!message.lines().any(|l| l.starts_with("Signed-off-by") || l.starts_with("X-Trailer")));
    }
}
