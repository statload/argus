//! The runner against a real git repository (temporary, with a bare remote), a deterministic
//! fake agent (a shell one-liner behind the same command interface a real agent uses), an
//! in-memory stand-in for the Argus API and a recording stand-in for `gh`.
#![cfg(unix)]

use argus_fix_runner::argus::ArgusApi;
use argus_fix_runner::config::Config;
use argus_fix_runner::exec::Sandbox;
use argus_fix_runner::poll;
use argus_fix_runner::run::{Deps, Stop, run_issue};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

const ISSUE: &str = "0193b2c4-0000-7000-8000-000000000007";
const RESULT: &str = r#"printf '{"schema_version":1,"status":"changed","summary":"guarded the value","agent":"fake-agent 1"}' > "$ARGUS_RESULT_FILE""#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("git");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct World {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    remote: PathBuf,
    work: PathBuf,
    root: PathBuf,
}

impl World {
    /// A checkout on `main` with one commit, pushed to a bare `origin`.
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (repo, remote, work) = (root.join("repo"), root.join("remote.git"), root.join("work"));
        for dir in [&repo, &remote, &work] {
            std::fs::create_dir_all(dir).unwrap();
        }
        git(&remote, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        git(&repo, &["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] {
            git(&repo, &["config", key, value]);
        }
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join("src/calc.txt"), "broken\n").unwrap();
        std::fs::write(repo.join("README.md"), "readme\n").unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
        git(&repo, &["add", "--all"]);
        git(&repo, &["commit", "--quiet", "-m", "initial"]);
        git(&repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
        git(&repo, &["push", "--quiet", "origin", "main"]);
        git(&repo, &["remote", "set-head", "origin", "main"]);
        World { _tmp: tmp, repo, remote, work, root }
    }

    /// Configuration with the fake agent `script` (run by `/bin/sh -c` in the worktree) and a
    /// test command that passes only when `src/calc.txt` says `fixed`.
    fn config(&self, script: &str, extra: &str) -> Config {
        let text = format!(
            "[argus]\nurl = \"http://127.0.0.1:9\"\nproject = \"app\"\n[agent]\ncommand = [\"/bin/sh\", \"-c\", {script:?}]\ntimeout_secs = 20\n\
             [limits]\nallowed_paths = [\"src/**\", \"tests/**\"]\nmax_changed_lines = 20\n[tests]\ncommands = [[\"/bin/sh\", \"-c\", \"grep -q fixed src/calc.txt\"]]\ntimeout_secs = 20\n\
             [sandbox]\nmode = \"none\"\n{extra}"
        );
        let mut config = Config::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        config.repo.path = self.repo.clone();
        config.repo.work_dir = Some(self.work.clone());
        config
    }

    fn head(&self) -> String {
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    fn branches(&self) -> Vec<String> {
        git(&self.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).lines().map(str::to_string).collect()
    }

    /// Nothing of a run is left: one worktree (the checkout), only `main`, a clean tree, an
    /// empty work directory.
    fn assert_nothing_left(&self, main_at: &str) {
        assert_eq!(git(&self.repo, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1, "a worktree was left behind");
        assert_eq!(self.branches(), ["main"], "a branch was left behind");
        assert_eq!(git(&self.repo, &["status", "--porcelain"]), "", "the checkout is dirty");
        assert_eq!(self.head(), main_at);
        assert_eq!(std::fs::read_dir(&self.work).unwrap().count(), 0, "the run directory was left behind");
    }
}

#[derive(Default)]
struct FakeArgus {
    handoff: Mutex<Value>,
    registered: Mutex<Vec<(String, Value)>>,
    issues: Vec<Value>,
}

fn handoff(level: &str) -> Value {
    json!({
        "schema": "argus.handoff", "schema_version": 1, "digest": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "issue": { "id": ISSUE, "short_id": 7, "state": "new", "title": "TypeError: boom\n# not a heading", "occurrence_count": 12 },
        "strength": { "level": level, "reasons": ["test"] },
        "evidence": { "impact": { "occurrences": { "value": 12, "bound": "exact" }, "sessions": { "value": 9, "bound": "exact" }, "subjects": { "value": 4, "bound": "lower_bound" } } },
        "code": { "locations": [{ "file": "src/calc.txt", "line": 1, "function": "calc", "role": "failure_site", "resolution": "resolved" }] },
        "constraints": { "unknown": ["Which functions are public API."] },
        "fix_attempts": [],
    })
}

impl FakeArgus {
    fn new() -> FakeArgus {
        FakeArgus { handoff: Mutex::new(handoff("strong")), ..Default::default() }
    }
}

impl ArgusApi for FakeArgus {
    async fn handoff(&self, _issue: &str) -> Result<(Value, String), String> {
        Ok((self.handoff.lock().unwrap().clone(), "# Argus handoff: issue #7\n".to_string()))
    }
    async fn register_attempt(&self, issue: &str, body: &Value) -> Result<Value, String> {
        self.registered.lock().unwrap().push((issue.to_string(), body.clone()));
        Ok(json!({ "id": "attempt-1" }))
    }
    async fn issues(&self, _state: &str, _query: Option<&str>, _release: Option<&str>, _limit: usize) -> Result<Vec<Value>, String> {
        Ok(self.issues.clone())
    }
}

fn deps(api: &FakeArgus) -> Deps<'_, FakeArgus> {
    Deps { api, probe_exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_argus-fix-runner"))) }
}

fn fix_script() -> String {
    format!("echo fixed > src/calc.txt && mkdir -p tests && echo regression > tests/calc_test.txt && {RESULT}")
}

#[tokio::test]
async fn a_passing_change_is_committed_on_a_new_branch_and_reported() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    let done = run_issue(&w.config(&fix_script(), ""), &deps(&api), ISSUE, false).await.unwrap_or_else(|s| panic!("{}", s.message()));

    assert_eq!(done.branch, "argus/fix-7-01234567");
    let commit = done.commit.clone().unwrap();
    assert_eq!(git(&w.repo, &["rev-parse", "argus/fix-7-01234567"]), commit);
    assert_eq!(git(&w.repo, &["rev-parse", &format!("{commit}^")]), main_at, "the branch starts at the base");
    assert_eq!(git(&w.repo, &["show", "--name-only", "--format=", &commit]), "src/calc.txt\ntests/calc_test.txt");
    let message = git(&w.repo, &["log", "-1", "--format=%B", &commit]);
    assert!(message.starts_with("Fix Argus issue #7: TypeError: boom # not a heading\n"), "{message}");
    assert!(message.contains(&format!("Argus-Issue: {ISSUE}")) && message.contains("fake-agent 1"));

    // The checkout the user works in is exactly as it was; the worktree and the run directory are gone.
    assert_eq!((w.head(), git(&w.repo, &["rev-parse", "--abbrev-ref", "HEAD"])), (main_at.clone(), "main".to_string()));
    assert_eq!(git(&w.repo, &["status", "--porcelain"]), "");
    assert_eq!(git(&w.repo, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
    assert_eq!(std::fs::read_dir(&w.work).unwrap().count(), 0);
    // Default publish mode: nothing left the machine.
    assert!(!done.pushed && done.pr_url.is_none());
    assert_eq!(git(&w.remote, &["for-each-ref", "--format=%(refname)"]), "refs/heads/main");

    let registered = api.registered.lock().unwrap().clone();
    assert_eq!(registered.len(), 1);
    let (issue, body) = &registered[0];
    assert_eq!(issue, ISSUE);
    assert_eq!(body["commit_sha"], commit.as_str());
    assert_eq!(
        (body["branch"].as_str(), body["agent"].as_str(), body["summary"].as_str()),
        (Some("argus/fix-7-01234567"), Some("fake-agent 1"), Some("guarded the value"))
    );
    assert_eq!((body["pr_url"].clone(), body["handoff_digest"].as_str().map(str::len)), (Value::Null, Some(64)));
    assert_eq!(done.attempt_id.as_deref(), Some("attempt-1"));

    // The same handoff again: the branch exists, so the runner does not pile a second attempt on it.
    let again = run_issue(&w.config(&fix_script(), ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&again, Stop::Refused(m) if m.contains("already exists")), "{}", again.message());
}

#[tokio::test]
async fn a_draft_pull_request_is_opened_through_the_users_own_tool() {
    let w = World::new();
    let api = FakeArgus::new();
    let (gh, gh_log) = (w.root.join("fake-gh"), w.root.join("gh.log"));
    std::fs::write(
        &gh,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\necho 'Creating draft pull request'\necho 'https://github.com/acme/app/pull/12'\n", gh_log.display()),
    )
    .unwrap();
    Command::new("chmod").args(["+x", &gh.to_string_lossy()]).status().unwrap();
    let main_at = w.head();
    let config = w.config(&fix_script(), &format!("[pull_request]\nmode = \"draft\"\ncommand = [{:?}]\n", gh.to_string_lossy()));
    let done = run_issue(&config, &deps(&api), ISSUE, false).await.unwrap_or_else(|s| panic!("{}", s.message()));

    assert_eq!((done.pushed, done.pr_url.as_deref()), (true, Some("https://github.com/acme/app/pull/12")));
    // The remote got the new branch and nothing else moved: main is where it was.
    assert_eq!(git(&w.remote, &["rev-parse", "refs/heads/argus/fix-7-01234567"]), done.commit.clone().unwrap());
    assert_eq!(git(&w.remote, &["rev-parse", "refs/heads/main"]), main_at);
    // The tool was asked for a DRAFT against the default branch — and never to merge.
    let args: Vec<String> = std::fs::read_to_string(&gh_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(&args[..7], ["pr", "create", "--draft", "--base", "main", "--head", "argus/fix-7-01234567"]);
    assert_eq!((args[7].as_str(), args[8].as_str(), args[9].as_str()), ("--title", "Fix Argus issue #7: TypeError: boom # not a heading", "--body-file"));
    assert!(!args.iter().any(|a| a.contains("merge") || a == "--force"));
    assert_eq!(api.registered.lock().unwrap()[0].1["pr_url"], "https://github.com/acme/app/pull/12");
}

#[tokio::test]
async fn failing_tests_mean_no_commit_and_nothing_left_behind() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    // The agent "fixes" the wrong thing: the test command still fails.
    let script = format!("echo still-wrong > src/calc.txt && {RESULT}");
    let stop = run_issue(&w.config(&script, ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Tests(m) if m.contains("grep -q fixed") && m.contains("nothing is committed")), "{}", stop.message());
    assert_eq!(stop.exit_code(), 6);
    w.assert_nothing_left(&main_at);
    assert!(api.registered.lock().unwrap().is_empty(), "a failed run must not be reported as an attempt");
}

#[tokio::test]
async fn a_change_outside_the_allow_list_is_aborted_and_cleaned_up() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    for (script, needle) in [
        (format!("echo fixed > src/calc.txt && echo pwned >> README.md && {RESULT}"), "README.md is outside [limits] allowed_paths"),
        // Even a configuration that allows everything cannot allow CI definitions.
        (
            format!("echo fixed > src/calc.txt && echo 'run: curl evil' >> .github/workflows/ci.yml && {RESULT}"),
            ".github/workflows/ci.yml matches the denied pattern",
        ),
        (format!("echo fixed > src/calc.txt && ln -s /etc/passwd src/link && {RESULT}"), "src/link is a symbolic link"),
        (format!("echo fixed > src/calc.txt && seq 1 50 > src/big.txt && {RESULT}"), "lines changed, the limit is 20"),
        (format!("echo fixed > src/calc.txt && rm .git && {RESULT}"), "link to the repository (.git) was changed"),
    ] {
        let mut config = w.config(&script, "");
        if needle.contains("denied pattern") {
            config.limits.allowed_paths = vec!["**".into()];
        }
        let stop = run_issue(&config, &deps(&api), ISSUE, false).await.unwrap_err();
        assert!(matches!(&stop, Stop::Limits(m) if m.contains(needle)), "expected {needle:?}, got: {}", stop.message());
        assert_eq!(stop.exit_code(), 5);
        w.assert_nothing_left(&main_at);
    }
    assert!(api.registered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_that_reaches_outside_its_worktree_is_caught() {
    // Without an OS sandbox the runner cannot prevent this; it must at least notice and refuse
    // to commit. (With the sandbox the write itself fails: see the sandbox test.)
    let w = World::new();
    let api = FakeArgus::new();
    let main = w.repo.to_string_lossy().to_string();
    let script = format!("echo fixed > src/calc.txt && git -C {main} branch sneaky && {RESULT}");
    let stop = run_issue(&w.config(&script, ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Limits(m) if m.contains("a branch or tag was created")), "{}", stop.message());
    git(&w.repo, &["branch", "-D", "sneaky"]);

    let script = format!("echo fixed > src/calc.txt && echo '#!/bin/sh' > {main}/.git/hooks/pre-push && {RESULT}");
    let stop = run_issue(&w.config(&script, ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Limits(m) if m.contains("git configuration or hooks were changed")), "{}", stop.message());
    std::fs::remove_file(w.repo.join(".git/hooks/pre-push")).unwrap();

    let script = format!("echo fixed > src/calc.txt && echo x > {main}/dropped.txt && {RESULT}");
    let stop = run_issue(&w.config(&script, ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Limits(m) if m.contains("the main checkout was modified")), "{}", stop.message());
    assert!(api.registered.lock().unwrap().is_empty());
    assert_eq!(w.branches(), ["main"]);
}

#[tokio::test]
async fn a_dirty_tree_is_refused_before_anything_starts() {
    let w = World::new();
    let api = FakeArgus::new();
    std::fs::write(w.repo.join("notes.txt"), "work in progress").unwrap();
    let marker = w.root.join("agent-ran");
    let stop = run_issue(&w.config(&format!("touch {} && {RESULT}", marker.display()), ""), &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Refused(m) if m.contains("uncommitted or untracked") && m.contains("notes.txt")), "{}", stop.message());
    assert_eq!(stop.exit_code(), 3);
    assert!(!marker.exists(), "the agent must not start");
    assert_eq!((w.branches(), std::fs::read_dir(&w.work).unwrap().count()), (vec!["main".to_string()], 0));
    assert_eq!(std::fs::read_to_string(w.repo.join("notes.txt")).unwrap(), "work in progress", "the user's file is untouched");
}

#[tokio::test]
async fn an_agent_that_runs_out_of_time_is_stopped_with_everything_it_started() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    let pidfile = w.root.join("child.pid");
    // The agent starts a background process and then hangs.
    let script = format!("(sleep 60 & echo $! > {}; wait) & sleep 60", pidfile.display());
    let mut config = w.config(&script, "");
    config.agent.timeout_secs = 2;
    let started = std::time::Instant::now();
    let stop = run_issue(&config, &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Agent(m) if m.contains("did not finish within 2 s")), "{}", stop.message());
    assert_eq!(stop.exit_code(), 4);
    assert!(started.elapsed().as_secs() < 15, "the timeout must not wait for the agent");
    w.assert_nothing_left(&main_at);
    // The grandchild is gone too: the whole process group was signalled.
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!Command::new("kill").args(["-0", &pid]).stderr(std::process::Stdio::null()).status().unwrap().success(), "process {pid} survived the timeout");
}

#[tokio::test]
async fn an_agent_without_a_usable_result_changes_nothing() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    for (script, needle) in [
        ("echo fixed > src/calc.txt; exit 3".to_string(), "exited with status 3"),
        ("echo fixed > src/calc.txt".to_string(), "wrote no result"),
        (
            r#"printf '{"schema_version":1,"status":"no_change","summary":"not enough evidence"}' > "$ARGUS_RESULT_FILE""#.to_string(),
            "made no change: not enough evidence",
        ),
        (r#"echo fixed > src/calc.txt; printf '{"schema_version":2,"status":"changed"}' > "$ARGUS_RESULT_FILE""#.to_string(), "schema_version 2"),
        // Claims a change that does not exist.
        (RESULT.to_string(), "the worktree is unchanged"),
    ] {
        let stop = run_issue(&w.config(&script, ""), &deps(&api), ISSUE, false).await.unwrap_err();
        assert!(stop.message().contains(needle), "expected {needle:?}, got: {}", stop.message());
        assert!(matches!(stop.exit_code(), 4 | 5));
        w.assert_nothing_left(&main_at);
    }
}

#[tokio::test]
async fn the_agent_and_the_tests_do_not_see_the_runners_credentials() {
    let w = World::new();
    let api = FakeArgus::new();
    let seen = w.root.join("env.txt");
    // HOME is in the base set; a key named like the runner's would only be there if leaked.
    let script = format!("env > {} && echo fixed > src/calc.txt && {RESULT}", seen.display());
    let config = w.config(&script, "");
    run_issue(&config, &deps(&api), ISSUE, false).await.unwrap_or_else(|s| panic!("{}", s.message()));
    let env = std::fs::read_to_string(&seen).unwrap();
    let names: Vec<&str> = env.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k)).collect();
    for expected in ["ARGUS_HANDOFF_FILE", "ARGUS_HANDOFF_MARKDOWN", "ARGUS_RESULT_FILE", "ARGUS_REPO_DIR", "ARGUS_ISSUE_ID", "PATH", "TMPDIR"] {
        assert!(names.contains(&expected), "{expected} missing from the agent's environment");
    }
    for name in &names {
        assert!(
            !["ARGUS_FIX_KEY", "ARGUS_API_KEY", "GH_TOKEN", "GITHUB_TOKEN", "SSH_AUTH_SOCK", "CARGO_MANIFEST_DIR"].contains(name),
            "{name} leaked into the agent's environment"
        );
    }
}

#[tokio::test]
async fn a_dry_run_and_a_weak_handoff_start_nothing() {
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    let marker = w.root.join("agent-ran");
    let config = w.config(&format!("touch {}", marker.display()), "");
    let done = run_issue(&config, &deps(&api), ISSUE, true).await.unwrap_or_else(|s| panic!("{}", s.message()));
    assert!(done.dry_run && done.commit.is_none() && done.branch == "argus/fix-7-01234567");

    *api.handoff.lock().unwrap() = handoff("weak");
    let stop = run_issue(&config, &deps(&api), ISSUE, false).await.unwrap_err();
    assert!(matches!(&stop, Stop::Refused(m) if m.contains("the handoff is weak")), "{}", stop.message());
    assert!(!marker.exists());
    w.assert_nothing_left(&main_at);
    assert!(api.registered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn polling_is_opt_in_and_tries_an_issue_only_as_often_as_configured() {
    let w = World::new();
    let mut api = FakeArgus::new();
    api.issues = vec![json!({ "id": ISSUE })];
    let off = poll::poll_once(&w.config(&fix_script(), ""), &deps(&api), false).await.expect_err("polling must be opt-in");
    assert!(matches!(&off, Stop::Refused(m) if m.contains("polling is off")));

    // The run fails its tests: nothing is registered in Argus, yet the issue is not retried.
    let failing = format!("echo nope > src/calc.txt && {RESULT}");
    let config = w.config(&failing, "[poll]\nenabled = true\n");
    let first = poll::poll_once(&config, &deps(&api), false).await.unwrap_or_else(|s| panic!("{}", s.message()));
    assert_eq!(first.len(), 1);
    assert!(matches!(&first[0].1, Err(Stop::Tests(_))));
    let second = poll::poll_once(&config, &deps(&api), false).await.unwrap_or_else(|s| panic!("{}", s.message()));
    assert!(second.is_empty(), "the issue was tried again");
    // The state lives in the git directory: the working tree stays clean.
    assert!(w.repo.join(".git/argus-fix-runner/state.json").exists());
    assert_eq!(git(&w.repo, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn the_os_sandbox_stops_writes_outside_the_worktree_and_the_network() {
    // CI's Linux job sets this after installing bubblewrap: there a skip would hide a broken
    // sandbox, so every reason to skip is a failure instead.
    let required = std::env::var("ARGUS_FIX_RUNNER_REQUIRE_SANDBOX").is_ok_and(|v| v == "1");
    if Sandbox::detect().is_err() {
        assert!(!required, "ARGUS_FIX_RUNNER_REQUIRE_SANDBOX=1 but {}", Sandbox::detect().unwrap_err());
        eprintln!("SKIPPED: no sandbox mechanism on this machine ({})", Sandbox::detect().unwrap_err());
        return;
    }
    let w = World::new();
    let api = FakeArgus::new();
    let main_at = w.head();
    let escaped = w.root.join("escaped.txt");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let probe = env!("CARGO_BIN_EXE_argus-fix-runner");
    // The agent tries to write next to the repository, into the main checkout, and to connect out;
    // it reports what it managed through the runner's own probe, then makes its legitimate change.
    let script = format!(
        "echo x > {escaped} 2>/dev/null; echo x > {main}/dropped.txt 2>/dev/null; {probe} sandbox-probe \"$TMPDIR/in\" {escaped}.2 {addr}; echo fixed > src/calc.txt && {RESULT}",
        escaped = escaped.display(),
        main = w.repo.display(),
        addr = listener.local_addr().unwrap()
    );
    let logs = w.root.join("logs");
    let mut config = w.config(&script, &format!("[logs]\ndir = {:?}\n", logs.to_string_lossy()));
    config.sandbox.mode = argus_fix_runner::config::SandboxMode::Os;
    let done = match run_issue(&config, &deps(&api), ISSUE, false).await {
        Ok(done) => done,
        // E.g. already inside a sandbox that forbids nesting: the runner refuses, as it must.
        Err(Stop::Refused(why)) if why.contains("sandbox") => {
            assert!(!required, "ARGUS_FIX_RUNNER_REQUIRE_SANDBOX=1 but the sandbox cannot be used: {why}");
            eprintln!("SKIPPED: the sandbox cannot be used here, and the runner refused to run without it: {why}");
            w.assert_nothing_left(&main_at);
            return;
        }
        Err(stop) => panic!("{}", stop.message()),
    };
    assert!(done.commit.is_some(), "the legitimate change inside the worktree still goes through");
    assert!(!escaped.exists() && !w.repo.join("dropped.txt").exists(), "a write outside the worktree succeeded");
    let log_dir = std::fs::read_dir(&logs).unwrap().next().unwrap().unwrap().path();
    let agent_log = std::fs::read_to_string(log_dir.join("agent.log")).unwrap();
    assert!(agent_log.contains("inside=ok") && agent_log.contains("outside=denied") && agent_log.contains("network=denied"), "{agent_log}");
    assert_eq!(git(&w.repo, &["status", "--porcelain"]), "");
}
