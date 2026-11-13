//! `argus-fix-runner` command line. Exit codes: 0 done (or nothing to do), 1 internal error,
//! 2 usage or configuration, 3 refused (a precondition does not hold), 4 agent failed or made
//! no change, 5 change outside the limits, 6 tests failed, 7 committed but not fully published.

use argus_fix_runner::adapter::{self, ClaudeCode};
use argus_fix_runner::argus::HttpArgus;
use argus_fix_runner::config::{Config, SandboxMode};
use argus_fix_runner::exec::Sandbox;
use argus_fix_runner::run::{Deps, Done, Stop, run_issue};
use argus_fix_runner::{git, poll};
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "argus-fix-runner",
    version,
    about = "Runs a coding agent on an Argus handoff in your own checkout: worktree, limits, tests, draft pull request. Never merges."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct ConfigArg {
    /// Path of the configuration file.
    #[arg(long, default_value = "argus-fix.toml", env = "ARGUS_FIX_CONFIG")]
    config: PathBuf,
}

#[derive(Subcommand)]
enum Command {
    /// Work on one issue.
    Run {
        #[command(flatten)]
        config: ConfigArg,
        /// Issue UUID or short numeric id.
        #[arg(long)]
        issue: String,
        /// Check everything that needs neither a worktree nor the agent, print the plan, stop.
        #[arg(long)]
        dry_run: bool,
    },
    /// Pick issues matching `[poll]` and work on them (opt-in: `[poll] enabled = true`).
    Poll {
        #[command(flatten)]
        config: ConfigArg,
        #[arg(long)]
        dry_run: bool,
        /// Keep polling at this interval instead of making one pass.
        #[arg(long)]
        interval_secs: Option<u64>,
    },
    /// Validate the configuration and report what the runner would rely on. Starts nothing.
    Check {
        #[command(flatten)]
        config: ConfigArg,
    },
    /// Agent commands shipped with the runner, for use as `[agent] command`.
    Adapter {
        #[command(subcommand)]
        adapter: Adapter,
    },
    /// Internal: what the sandbox self-test runs inside the sandbox.
    #[command(hide = true)]
    SandboxProbe { inside: PathBuf, outside: PathBuf, address: String },
}

#[derive(Subcommand)]
enum Adapter {
    /// Claude Code in headless mode (`claude -p --restricted`). Needs `[agent] network = true`.
    ClaudeCode {
        #[arg(long, default_value = "claude")]
        claude_bin: String,
        /// Model alias or name passed to `claude --model`. Default: Claude Code's own default.
        #[arg(long)]
        model: Option<String>,
        /// Spending cap passed to `claude --max-budget-usd`.
        #[arg(long, default_value_t = 2.0)]
        max_budget_usd: f64,
    },
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("ARGUS_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_target(false).init();
}

fn load(arg: &ConfigArg) -> Result<(Config, HttpArgus), String> {
    let config = Config::load(&arg.config)?;
    let key = std::env::var(&config.argus.api_key_env)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| format!("the environment variable {} (a `fix` key of the Argus project) is not set", config.argus.api_key_env))?;
    let api = HttpArgus::new(&config.argus.url, &config.argus.project, key.trim().to_string())?;
    Ok((config, api))
}

fn report(result: &Result<Done, Stop>) -> u8 {
    match result {
        Ok(done) if done.dry_run => {
            println!("dry run ok: issue {} would be worked on in branch {}", done.issue_id, done.branch);
            0
        }
        Ok(done) => {
            println!("done: issue {} → branch {} at {}", done.issue_id, done.branch, done.commit.as_deref().unwrap_or("?"));
            if let Some(url) = &done.pr_url {
                println!("draft pull request: {url}");
            }
            if let Some(id) = &done.attempt_id {
                println!("fix attempt: {id}");
            }
            0
        }
        Err(stop) => {
            eprintln!("argus-fix-runner: {}", stop.message());
            stop.exit_code() as u8
        }
    }
}

/// Writes inside, writes outside, connects — and says what the sandbox let through.
fn sandbox_probe(inside: &std::path::Path, outside: &std::path::Path, address: &str) {
    let verdict = |ok: bool| if ok { "ok" } else { "denied" };
    println!("inside={}", verdict(std::fs::write(inside, b"probe").is_ok()));
    println!("outside={}", verdict(std::fs::write(outside, b"probe").is_ok()));
    let reached = address.parse().ok().is_some_and(|a| std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_secs(3)).is_ok());
    println!("network={}", verdict(reached));
}

async fn check(arg: &ConfigArg) -> Result<(), String> {
    let config = Config::load(&arg.config)?;
    println!("ok    configuration: {}", arg.config.display());
    let repo = git::toplevel(&config.repo.path).await?;
    println!("ok    repository: {}", repo.display());
    let dirty = git::dirty_files(&repo).await?;
    println!(
        "{}  working tree: {}",
        if dirty.is_empty() { "ok  " } else { "FAIL" },
        if dirty.is_empty() { "clean".to_string() } else { format!("{} uncommitted or untracked path(s); a run would be refused", dirty.len()) }
    );
    println!("ok    base: {} = {}", config.repo.base, git::commit_of(&repo, &config.repo.base).await?);
    match config.sandbox.mode {
        SandboxMode::None => println!("WARN  sandbox: none — agent and tests run unconfined"),
        SandboxMode::Os => {
            println!("ok    sandbox: {} (proven by a self-test at the start of every run)", Sandbox::detect().map_err(|e| format!("sandbox: {e}"))?.describe())
        }
    }
    println!("{}  key: environment variable {}", if std::env::var_os(&config.argus.api_key_env).is_some() { "ok  " } else { "FAIL" }, config.argus.api_key_env);
    println!("      publish: {:?}; agent network: {}; tests network: {}", config.pull_request.mode, config.agent.network, config.tests.network);
    if !dirty.is_empty() {
        return Err("the working tree is not clean".into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::SandboxProbe { inside, outside, address } = &cli.command {
        sandbox_probe(inside, outside, address);
        return ExitCode::SUCCESS;
    }
    init_logging();
    let probe_exe = std::env::current_exe().ok();
    let usage = |e: String| {
        eprintln!("argus-fix-runner: {e}");
        ExitCode::from(2)
    };
    match cli.command {
        Command::Run { config, issue, dry_run } => {
            let (config, api) = match load(&config) {
                Ok(loaded) => loaded,
                Err(e) => return usage(e),
            };
            ExitCode::from(report(&run_issue(&config, &Deps { api: &api, probe_exe }, &issue, dry_run).await))
        }
        Command::Poll { config, dry_run, interval_secs } => {
            let (config, api) = match load(&config) {
                Ok(loaded) => loaded,
                Err(e) => return usage(e),
            };
            let deps = Deps { api: &api, probe_exe };
            loop {
                let worst = match poll::poll_once(&config, &deps, dry_run).await {
                    Ok(results) => results.iter().map(|(_, r)| report(r)).max().unwrap_or(0),
                    Err(stop) => report(&Err(stop)),
                };
                match interval_secs {
                    // A refusal (polling off, unreadable state) will not get better by waiting.
                    Some(secs) if worst != 3 => tokio::time::sleep(std::time::Duration::from_secs(secs.max(10))).await,
                    _ => return ExitCode::from(worst),
                }
            }
        }
        Command::Check { config } => match check(&config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => usage(e),
        },
        Command::Adapter { adapter: Adapter::ClaudeCode { claude_bin, model, max_budget_usd } } => {
            match adapter::run_claude_code(&ClaudeCode { claude_bin, model, max_budget_usd }).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("claude-code adapter: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Command::SandboxProbe { .. } => ExitCode::SUCCESS,
    }
}
