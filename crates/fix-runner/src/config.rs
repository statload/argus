//! `argus-fix.toml`: everything the runner is allowed to do is written down here by the person
//! who owns the checkout. Documented in docs/fix-runner.md. Unknown keys are refused — a typo in
//! a limit must not silently become "no limit".

use serde::Deserialize;
use std::path::{Path, PathBuf};

use crate::paths;

/// Never handed to the agent or the tests, whatever `pass_env` says: with these a process that
/// reads attacker-influenced text could write to Argus or to the repository host.
pub const NEVER_PASSED_ENV: &[&str] = &["ARGUS_FIX_KEY", "ARGUS_API_KEY", "GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITLAB_TOKEN", "SSH_AUTH_SOCK"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub argus: Argus,
    #[serde(default)]
    pub repo: Repo,
    pub agent: Agent,
    pub limits: Limits,
    pub tests: Tests,
    #[serde(default)]
    pub sandbox: Sandbox,
    #[serde(default)]
    pub pull_request: PullRequest,
    #[serde(default)]
    pub poll: Poll,
    #[serde(default)]
    pub logs: Logs,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Argus {
    /// Base URL of the Argus server.
    pub url: String,
    /// Project id or slug.
    pub project: String,
    /// NAME of the environment variable that holds a `fix` key. The key is never in the file.
    #[serde(default = "default_key_env")]
    pub api_key_env: String,
}

fn default_key_env() -> String {
    "ARGUS_FIX_KEY".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    /// The checkout the runner works from. Relative to the config file.
    #[serde(default = "default_repo_path")]
    pub path: PathBuf,
    /// Ref the fix branch starts from.
    #[serde(default = "default_base")]
    pub base: String,
    #[serde(default = "default_remote")]
    pub remote: String,
    /// The branch pull requests target. Default: what `refs/remotes/<remote>/HEAD` points at.
    pub default_branch: Option<String>,
    #[serde(default = "default_prefix")]
    pub branch_prefix: String,
    /// Where the temporary worktree is created. Default: the system temp directory.
    pub work_dir: Option<PathBuf>,
}

fn default_repo_path() -> PathBuf {
    ".".into()
}
fn default_base() -> String {
    "HEAD".into()
}
fn default_remote() -> String {
    "origin".into()
}
fn default_prefix() -> String {
    "argus/fix-".into()
}

impl Default for Repo {
    fn default() -> Self {
        Repo {
            path: default_repo_path(),
            base: default_base(),
            remote: default_remote(),
            default_branch: None,
            branch_prefix: default_prefix(),
            work_dir: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// Program and arguments. `{handoff}`, `{handoff_markdown}`, `{repo}` and `{result}` are
    /// replaced in arguments; the same values are in the environment (docs/fix-runner.md).
    pub command: Vec<String>,
    #[serde(default = "default_agent_timeout")]
    pub timeout_secs: u64,
    /// Whether the agent process may use the network. A hosted model needs it.
    #[serde(default)]
    pub network: bool,
    /// Names of environment variables passed through to the agent, beyond the basic set.
    #[serde(default)]
    pub pass_env: Vec<String>,
    /// Reported to Argus as the attempt's agent when the agent's result names none.
    pub name: Option<String>,
}

fn default_agent_timeout() -> u64 {
    900
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_max_files")]
    pub max_changed_files: usize,
    /// Added plus deleted lines over all files.
    #[serde(default = "default_max_lines")]
    pub max_changed_lines: usize,
    /// Glob patterns (`*`, `?`, `**`) a changed path must match. No default: say where an
    /// agent may write.
    pub allowed_paths: Vec<String>,
    /// Additional patterns that are refused even inside `allowed_paths`.
    #[serde(default)]
    pub denied_paths: Vec<String>,
    #[serde(default)]
    pub allow_binary: bool,
    /// Weakest handoff the runner acts on: `strong`, `partial` or `weak`.
    #[serde(default = "default_min_strength")]
    pub min_strength: String,
}

fn default_max_files() -> usize {
    10
}
fn default_max_lines() -> usize {
    400
}
fn default_min_strength() -> String {
    "partial".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tests {
    /// Each command is a program with its arguments; all must exit 0, in order.
    pub commands: Vec<Vec<String>>,
    /// Wall clock for each command.
    #[serde(default = "default_test_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub pass_env: Vec<String>,
}

fn default_test_timeout() -> u64 {
    1200
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// `sandbox-exec` on macOS, `bwrap` on Linux. The runner refuses to start without it.
    Os,
    /// No operating-system confinement: only the checks after the fact remain.
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    #[serde(default = "default_sandbox_mode")]
    pub mode: SandboxMode,
    /// Directories the agent and the tests may write besides the worktree and the run's own
    /// temp directory (tool caches, the agent CLI's state directory). `~/` is expanded.
    #[serde(default)]
    pub extra_write_paths: Vec<String>,
}

fn default_sandbox_mode() -> SandboxMode {
    SandboxMode::Os
}

impl Default for Sandbox {
    fn default() -> Self {
        Sandbox { mode: default_sandbox_mode(), extra_write_paths: Vec::new() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrMode {
    /// Commit on a local branch and stop.
    None,
    /// Also push the branch to the remote.
    Push,
    /// Push and open a draft pull request.
    Draft,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequest {
    #[serde(default = "default_pr_mode")]
    pub mode: PrMode,
    /// The program that opens the pull request: the user's own `gh`. The runner appends
    /// `pr create --draft --base … --head … --title … --body-file …`.
    #[serde(default = "default_pr_command")]
    pub command: Vec<String>,
}

fn default_pr_mode() -> PrMode {
    PrMode::None
}
fn default_pr_command() -> Vec<String> {
    vec!["gh".into()]
}

impl Default for PullRequest {
    fn default() -> Self {
        PullRequest { mode: default_pr_mode(), command: default_pr_command() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    /// Polling is opt-in: without this, `poll` refuses to run.
    #[serde(default)]
    pub enabled: bool,
    /// Issue state to pick up: `new`, `acknowledged` or `regressed`.
    #[serde(default = "default_poll_state")]
    pub state: String,
    /// Only issues whose title or culprit contains this text.
    pub query: Option<String>,
    /// Only issues that occurred in this release.
    pub release: Option<String>,
    #[serde(default = "one")]
    pub max_issues_per_run: usize,
    /// Runs the runner starts for one issue, over all polls, successful or not.
    #[serde(default = "one")]
    pub max_attempts_per_issue: u32,
    /// Remembers which issues were tried. Default: `<git dir>/argus-fix-runner/state.json`.
    pub state_file: Option<PathBuf>,
}

fn default_poll_state() -> String {
    "new".into()
}
fn one<T: From<u8>>() -> T {
    T::from(1)
}

impl Default for Poll {
    fn default() -> Self {
        Poll { enabled: false, state: default_poll_state(), query: None, release: None, max_issues_per_run: 1, max_attempts_per_issue: 1, state_file: None }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    /// Keep the agent's and the tests' output here (one directory per run). Default: discarded
    /// with the run's temp directory after the tail was printed.
    pub dir: Option<PathBuf>,
}

fn env_name_ok(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !name.as_bytes()[0].is_ascii_digit()
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    /// Reads the file; relative paths in it are resolved against its directory.
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut config = Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let resolve = |p: &Path| dir.join(p); // `join` keeps an absolute path as it is
        config.repo.path = dir.join(&config.repo.path);
        config.repo.work_dir = config.repo.work_dir.as_deref().map(resolve);
        config.poll.state_file = config.poll.state_file.as_deref().map(resolve);
        config.logs.dir = config.logs.dir.as_deref().map(resolve);
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        let url = self.argus.url.trim_end_matches('/');
        let loopback = ["http://127.0.0.1", "http://localhost", "http://[::1]"].iter().any(|p| url == *p || url.starts_with(&format!("{p}:")));
        if !(url.starts_with("https://") || loopback) {
            return Err("[argus] url must be https (http is accepted for loopback only): the fix key travels with every request".into());
        }
        if self.argus.project.trim().is_empty() {
            return Err("[argus] project must be set".into());
        }
        if !env_name_ok(&self.argus.api_key_env) {
            return Err("[argus] api_key_env must be the NAME of an environment variable, not the key".into());
        }
        if self.agent.command.is_empty() || self.agent.command[0].trim().is_empty() {
            return Err("[agent] command must name a program".into());
        }
        if self.agent.timeout_secs == 0 || self.tests.timeout_secs == 0 {
            return Err("timeout_secs must be greater than 0".into());
        }
        for (section, names) in [("agent", &self.agent.pass_env), ("tests", &self.tests.pass_env)] {
            for name in names {
                if !env_name_ok(name) {
                    return Err(format!("[{section}] pass_env: {name:?} is not an environment variable name"));
                }
                if NEVER_PASSED_ENV.contains(&name.as_str()) || name == &self.argus.api_key_env {
                    return Err(format!(
                        "[{section}] pass_env: {name} is never passed on: it would give a process that reads untrusted text write access to Argus or the repository host"
                    ));
                }
            }
        }
        if self.limits.allowed_paths.is_empty() {
            return Err("[limits] allowed_paths must list at least one pattern: say where an agent may write".into());
        }
        for pattern in self.limits.allowed_paths.iter().chain(&self.limits.denied_paths) {
            paths::check_pattern(pattern).map_err(|e| format!("[limits] pattern {pattern:?}: {e}"))?;
        }
        if self.limits.max_changed_files == 0 || self.limits.max_changed_lines == 0 {
            return Err("[limits] max_changed_files and max_changed_lines must be greater than 0".into());
        }
        if !matches!(self.limits.min_strength.as_str(), "strong" | "partial" | "weak") {
            return Err("[limits] min_strength must be strong, partial or weak".into());
        }
        if self.tests.commands.is_empty() || self.tests.commands.iter().any(|c| c.is_empty() || c[0].trim().is_empty()) {
            return Err("[tests] commands must list at least one command: without a test gate nothing is committed".into());
        }
        let prefix = &self.repo.branch_prefix;
        if prefix.len() < 3
            || prefix.starts_with('-')
            || prefix.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
            || prefix.contains("..")
        {
            return Err("[repo] branch_prefix must be at least 3 characters that are valid in a git branch name".into());
        }
        if self.pull_request.command.is_empty() {
            return Err("[pull_request] command must name a program".into());
        }
        if !matches!(self.poll.state.as_str(), "new" | "acknowledged" | "regressed") {
            return Err("[poll] state must be new, acknowledged or regressed".into());
        }
        if self.poll.max_issues_per_run == 0 || self.poll.max_attempts_per_issue == 0 {
            return Err("[poll] max_issues_per_run and max_attempts_per_issue must be greater than 0".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [argus]
        url = "https://argus.example.com"
        project = "app"
        [agent]
        command = ["./agent.sh"]
        [limits]
        allowed_paths = ["src/**"]
        [tests]
        commands = [["make", "test"]]
    "#;

    #[test]
    fn the_defaults_are_the_cautious_choice() {
        let c = Config::parse(MINIMAL).unwrap();
        assert_eq!((c.sandbox.mode, c.pull_request.mode), (SandboxMode::Os, PrMode::None));
        assert!(!c.agent.network && !c.tests.network && !c.poll.enabled && !c.limits.allow_binary);
        assert_eq!((c.limits.max_changed_files, c.limits.max_changed_lines, c.limits.min_strength.as_str()), (10, 400, "partial"));
        assert_eq!((c.repo.branch_prefix.as_str(), c.argus.api_key_env.as_str()), ("argus/fix-", "ARGUS_FIX_KEY"));
    }

    #[test]
    fn the_documented_example_is_a_valid_configuration() {
        let c = Config::parse(include_str!("../argus-fix.example.toml")).unwrap();
        assert_eq!((c.pull_request.mode, c.agent.network, c.tests.network), (PrMode::Draft, true, false));
        assert_eq!(c.agent.command[..3], ["argus-fix-runner", "adapter", "claude-code"]);
    }

    #[test]
    fn unsafe_or_ambiguous_settings_are_refused() {
        let with = |from: &str, to: &str| Config::parse(&MINIMAL.replace(from, to)).err().unwrap_or_else(|| panic!("accepted {to}"));
        assert!(with("https://argus.example.com", "http://argus.example.com").contains("https"));
        assert!(Config::parse(&MINIMAL.replace("https://argus.example.com", "http://127.0.0.1:9000")).is_ok());
        assert!(with("allowed_paths = [\"src/**\"]", "allowed_paths = []").contains("allowed_paths"));
        assert!(with("allowed_paths = [\"src/**\"]", "allowed_paths = [\"../**\"]").contains("pattern"));
        assert!(with("commands = [[\"make\", \"test\"]]", "commands = []").contains("test gate"));
        assert!(with("command = [\"./agent.sh\"]", "command = [\"./agent.sh\"]\npass_env = [\"ARGUS_FIX_KEY\"]").contains("never passed"));
        assert!(with("command = [\"./agent.sh\"]", "command = [\"./agent.sh\"]\npass_env = [\"GH_TOKEN\"]").contains("never passed"));
        assert!(with("project = \"app\"", "project = \"app\"\napi_key_env = \"argus_fk_secret-value\"").contains("NAME"));
        // A misspelt limit must not become "no limit".
        assert!(with("allowed_paths", "max_changed_file = 3\nallowed_paths").contains("unknown field"));
        assert!(with("[tests]", "[sandbox]\nmode = \"off\"\n[tests]").contains("mode"));
        assert!(with("[tests]", "[repo]\nbranch_prefix = \"-x\"\n[tests]").contains("branch_prefix"));
    }
}
