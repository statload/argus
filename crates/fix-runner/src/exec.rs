//! Running other programs: a wall clock that kills the whole process group, an environment
//! built from an allow-list, output kept in files, and the operating-system sandbox around the
//! two kinds of program that execute untrusted input — the agent and the project's tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// What every child gets from the runner's own environment. Everything else is opt-in by name.
const BASE_ENV: &[&str] = &["PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ"];

#[derive(Debug)]
pub enum Outcome {
    Exited(i32),
    /// Killed by a signal that was not ours.
    Signalled,
    TimedOut,
}

impl Outcome {
    pub fn success(&self) -> bool {
        matches!(self, Outcome::Exited(0))
    }
}

/// The environment a confined child runs in: the base set, the names the configuration passes
/// through, and what the runner sets itself. Anything else the runner holds (its Argus key,
/// repository tokens) never reaches the child.
pub fn child_env(pass: &[String], set: &[(&str, String)]) -> BTreeMap<String, String> {
    child_env_from(|name| std::env::var(name).ok(), pass, set)
}

fn child_env_from(lookup: impl Fn(&str) -> Option<String>, pass: &[String], set: &[(&str, String)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for name in BASE_ENV.iter().copied().chain(pass.iter().map(String::as_str)) {
        if let Some(value) = lookup(name) {
            env.insert(name.to_string(), value);
        }
    }
    for (name, value) in set {
        env.insert(name.to_string(), value.clone());
    }
    env
}

/// What the sandbox allows a child to do.
#[derive(Debug, Clone)]
pub struct Confinement {
    /// Directories the child may write. Canonical paths.
    pub write: Vec<PathBuf>,
    pub network: bool,
}

/// Which mechanism confines children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sandbox {
    /// Configured off: children are not confined.
    Off,
    /// macOS `sandbox-exec` with a generated profile.
    SandboxExec,
    /// Linux `bwrap` (bubblewrap).
    Bwrap(PathBuf),
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|p| p.is_file()))
}

impl Sandbox {
    /// The mechanism this operating system offers, if any.
    pub fn detect() -> Result<Sandbox, String> {
        if cfg!(target_os = "macos") {
            return if Path::new("/usr/bin/sandbox-exec").is_file() { Ok(Sandbox::SandboxExec) } else { Err("/usr/bin/sandbox-exec is missing".into()) };
        }
        if cfg!(target_os = "linux") {
            return find_in_path("bwrap").map(Sandbox::Bwrap).ok_or_else(|| "bwrap (bubblewrap) is not installed".to_string());
        }
        Err("no sandbox mechanism is supported on this operating system".into())
    }

    pub fn describe(&self) -> String {
        match self {
            Sandbox::Off => "none (configured off)".into(),
            Sandbox::SandboxExec => "sandbox-exec".into(),
            Sandbox::Bwrap(path) => format!("bwrap ({})", path.display()),
        }
    }

    /// Wraps `argv` so that it runs confined. `Off` returns it unchanged.
    pub fn wrap(&self, argv: &[String], confinement: &Confinement) -> Vec<String> {
        match self {
            Sandbox::Off => argv.to_vec(),
            Sandbox::SandboxExec => {
                let mut out = vec!["/usr/bin/sandbox-exec".to_string(), "-p".to_string(), seatbelt_profile(confinement)];
                out.extend(argv.iter().cloned());
                out
            }
            Sandbox::Bwrap(bwrap) => {
                // The whole filesystem read-only, the listed directories writable on top of it.
                let mut out: Vec<String> = [bwrap.to_string_lossy().as_ref(), "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--die-with-parent"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                for dir in &confinement.write {
                    let dir = dir.to_string_lossy().to_string();
                    out.extend(["--bind".to_string(), dir.clone(), dir]);
                }
                if !confinement.network {
                    out.push("--unshare-net".into());
                }
                out.push("--".into());
                out.extend(argv.iter().cloned());
                out
            }
        }
    }
}

fn seatbelt_string(path: &Path) -> String {
    format!("\"{}\"", path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\""))
}

/// Everything is allowed except writing outside the listed directories and, unless configured,
/// any network access. Reads stay open: toolchains and the agent CLI live all over the disk.
fn seatbelt_profile(c: &Confinement) -> String {
    let mut profile = String::from("(version 1)\n(allow default)\n");
    if !c.network {
        profile.push_str("(deny network*)\n");
    }
    profile.push_str(
        "(deny file-write*)\n(allow file-write*\n  (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\") (subpath \"/dev/fd\")\n",
    );
    for dir in &c.write {
        // `literal` as well: an entry may be a single file (an agent CLI's state file).
        profile.push_str(&format!("  (subpath {0}) (literal {0})\n", seatbelt_string(dir)));
    }
    profile.push_str(")\n");
    profile
}

pub struct Run<'a> {
    pub argv: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub timeout: Duration,
    /// Combined stdout + stderr.
    pub log: &'a Path,
}

/// Sends a signal to a whole process group through `kill(1)`: the standard library offers no
/// group signal, and one tool invocation is preferable to an `unsafe` libc call here.
async fn signal_group(signal: &str, pgid: u32) {
    let _ = tokio::process::Command::new("kill")
        .args([signal, "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

/// Runs a program to completion or to its deadline. The child leads its own process group, so
/// a timeout ends everything it started, not just the first process.
pub async fn run(spec: &Run<'_>) -> std::io::Result<Outcome> {
    let log = std::fs::OpenOptions::new().create(true).append(true).open(spec.log)?;
    let mut command = tokio::process::Command::new(&spec.argv[0]);
    command
        .args(&spec.argv[1..])
        .current_dir(spec.cwd)
        .env_clear()
        .envs(spec.env)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let pgid = child.id();
    match tokio::time::timeout(spec.timeout, child.wait()).await {
        Ok(status) => {
            let status = status?;
            // Whatever the program left running in its group must not outlive the step.
            if let Some(pgid) = pgid {
                signal_group("-KILL", pgid).await;
            }
            Ok(status.code().map_or(Outcome::Signalled, Outcome::Exited))
        }
        Err(_) => {
            if let Some(pgid) = pgid {
                signal_group("-TERM", pgid).await;
                if tokio::time::timeout(Duration::from_secs(3), child.wait()).await.is_err() {
                    signal_group("-KILL", pgid).await;
                }
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            Ok(Outcome::TimedOut)
        }
    }
}

/// The last `max_lines` lines of a log file, for the report of a failed step.
pub fn tail(log: &Path, max_lines: usize) -> String {
    let Ok(bytes) = std::fs::read(log) else { return String::new() };
    // Bound what is read into the report even when a program printed megabytes on one line.
    let start = bytes.len().saturating_sub(16 * 1024);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(max_lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_child_environment_is_an_allow_list() {
        let parent = |name: &str| match name {
            "PATH" => Some("/usr/bin".to_string()),
            "ARGUS_FIX_KEY" => Some("argus_fk_secret".to_string()),
            "ARGUS_TEST_PASSTHROUGH" => Some("yes".to_string()),
            _ => None,
        };
        let env = child_env_from(parent, &["ARGUS_TEST_PASSTHROUGH".to_string(), "ARGUS_TEST_UNSET".to_string()], &[("ARGUS_RESULT_FILE", "/r".to_string())]);
        assert!(env.contains_key("PATH"));
        assert_eq!(env.get("ARGUS_TEST_PASSTHROUGH").map(String::as_str), Some("yes"));
        assert_eq!(env.get("ARGUS_RESULT_FILE").map(String::as_str), Some("/r"));
        assert!(!env.contains_key("ARGUS_FIX_KEY") && !env.contains_key("ARGUS_TEST_UNSET"));
        assert!(!env.values().any(|v| v.contains("argus_fk_secret")));
    }

    #[test]
    fn sandbox_wrappers_deny_by_default() {
        let c = Confinement { write: vec![PathBuf::from("/work/wt"), PathBuf::from("/work/with \"quote")], network: false };
        let argv = vec!["make".to_string(), "test".to_string()];
        assert_eq!(Sandbox::Off.wrap(&argv, &c), argv);

        let seatbelt = Sandbox::SandboxExec.wrap(&argv, &c);
        assert_eq!((seatbelt[0].as_str(), seatbelt[1].as_str(), &seatbelt[3..]), ("/usr/bin/sandbox-exec", "-p", &argv[..]));
        assert!(seatbelt[2].contains("(deny network*)") && seatbelt[2].contains("(deny file-write*)"));
        assert!(seatbelt[2].contains("(subpath \"/work/wt\") (literal \"/work/wt\")") && seatbelt[2].contains("(subpath \"/work/with \\\"quote\")"));
        let open = Sandbox::SandboxExec.wrap(&argv, &Confinement { network: true, ..c.clone() });
        assert!(!open[2].contains("deny network"));

        let bwrap = Sandbox::Bwrap("/usr/bin/bwrap".into()).wrap(&argv, &c);
        let joined = bwrap.join(" ");
        assert!(joined.starts_with("/usr/bin/bwrap --ro-bind / / ") && joined.contains("--bind /work/wt /work/wt") && joined.contains("--unshare-net"));
        assert!(joined.ends_with("-- make test"));
        assert!(!Sandbox::Bwrap("/usr/bin/bwrap".into()).wrap(&argv, &Confinement { network: true, ..c }).contains(&"--unshare-net".to_string()));
    }
}
