//! Opt-in polling: pick issues that match the configured filter and run each at most a
//! configured number of times. A failed run registers nothing in Argus, so the count of runs
//! per issue is kept locally — without it a poll would send the same hopeless issue to a paid
//! agent again and again.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::argus::ArgusApi;
use crate::config::Config;
use crate::git;
use crate::run::{Deps, Done, Stop, run_issue};

/// `{ "<issue id>": { "runs": 2, "last": "tests: …" } }`
pub struct State {
    path: PathBuf,
    issues: serde_json::Map<String, Value>,
}

impl State {
    pub fn load(path: &Path) -> Result<State, String> {
        let issues = match std::fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{} is not a runner state file ({e}); move it away to start over", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        Ok(State { path: path.to_path_buf(), issues })
    }

    pub fn runs(&self, issue: &str) -> u64 {
        self.issues.get(issue).and_then(|v| v["runs"].as_u64()).unwrap_or(0)
    }

    /// Counts a run before it starts: a runner that crashes mid-run must not retry forever.
    pub fn record(&mut self, issue: &str, last: &str) -> Result<(), String> {
        let runs = self.runs(issue) + if last == "started" { 1 } else { 0 };
        self.issues.insert(issue.to_string(), json!({ "runs": runs, "last": last }));
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        // Written next to the target and renamed, so an interrupted write cannot lose the counts.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.issues).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// One polling pass. Returns what each started run ended as.
pub async fn poll_once<A: ArgusApi>(cfg: &Config, deps: &Deps<'_, A>, dry_run: bool) -> Result<Vec<(String, Result<Done, Stop>)>, Stop> {
    if !cfg.poll.enabled {
        return Err(Stop::Refused("polling is off: set [poll] enabled = true to let the runner pick issues on its own".into()));
    }
    let state_path = match &cfg.poll.state_file {
        Some(path) => path.clone(),
        // Inside the git directory: never part of the working tree, so it cannot make it dirty.
        None => git::common_dir(&git::toplevel(&cfg.repo.path).await.map_err(Stop::Refused)?)
            .await
            .map_err(Stop::Internal)?
            .join("argus-fix-runner")
            .join("state.json"),
    };
    let mut state = State::load(&state_path).map_err(Stop::Refused)?;
    let listed = deps.api.issues(&cfg.poll.state, cfg.poll.query.as_deref(), cfg.poll.release.as_deref(), 50).await.map_err(Stop::Refused)?;
    let mut results = Vec::new();
    for issue in &listed {
        if results.len() >= cfg.poll.max_issues_per_run {
            break;
        }
        let Some(id) = issue["id"].as_str() else { continue };
        if state.runs(id) >= u64::from(cfg.poll.max_attempts_per_issue) {
            tracing::debug!(issue = id, "already tried the configured number of times; skipped");
            continue;
        }
        if !dry_run {
            state.record(id, "started").map_err(Stop::Internal)?;
        }
        let outcome = run_issue(cfg, deps, id, dry_run).await;
        if !dry_run {
            let last = match &outcome {
                Ok(done) => format!("committed {}", done.commit.as_deref().unwrap_or("?")),
                Err(stop) => crate::text::one_line(&stop.message(), 200),
            };
            state.record(id, &last).map_err(Stop::Internal)?;
        }
        results.push((id.to_string(), outcome));
    }
    if results.is_empty() {
        tracing::info!(listed = listed.len(), "no issue to work on");
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_are_counted_when_they_start_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state.json");
        let mut state = State::load(&path).unwrap();
        assert_eq!(state.runs("i1"), 0);
        state.record("i1", "started").unwrap();
        state.record("i1", "tests: failed").unwrap();
        state.record("i2", "started").unwrap();
        let again = State::load(&path).unwrap();
        assert_eq!((again.runs("i1"), again.runs("i2"), again.runs("i3")), (1, 1, 0));
        assert_eq!(again.issues["i1"]["last"], "tests: failed");
        std::fs::write(&path, b"not json").unwrap();
        assert!(State::load(&path).is_err());
    }
}
