//! The git commands the runner issues itself. All of them run outside the sandbox with the
//! user's own configuration and credentials, so none of them may be steered by what the agent
//! left behind: hooks are disabled for every invocation, external diff and textconv drivers are
//! not used, and nothing here ever passes `--force` or a `+` refspec.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);
const REMOTE_TIMEOUT: Duration = Duration::from_secs(300);

async fn git_with(cwd: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    let mut command = tokio::process::Command::new("git");
    command
        // A hook is a program from the repository's git directory; the agent may have been able to write there.
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let what = format!("git {}", args.join(" "));
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| format!("{what} did not finish in {} s", timeout.as_secs()))?
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!("{what} failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(output.stdout)
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&git_with(cwd, args, LOCAL_TIMEOUT).await?).trim().to_string())
}

/// Root of the checkout `path` is in, canonical.
pub async fn toplevel(path: &Path) -> Result<PathBuf, String> {
    let root = git(path, &["rev-parse", "--show-toplevel"]).await.map_err(|e| format!("{} is not a git checkout ({e})", path.display()))?;
    PathBuf::from(root).canonicalize().map_err(|e| e.to_string())
}

/// The repository's shared git directory (the same for every worktree), canonical.
pub async fn common_dir(repo: &Path) -> Result<PathBuf, String> {
    let dir = PathBuf::from(git(repo, &["rev-parse", "--git-common-dir"]).await?);
    if dir.is_absolute() { dir } else { repo.join(dir) }.canonicalize().map_err(|e| e.to_string())
}

/// Uncommitted or untracked files, as `git status --porcelain` lists them.
pub async fn dirty_files(dir: &Path) -> Result<Vec<String>, String> {
    Ok(git(dir, &["status", "--porcelain"]).await?.lines().map(str::to_string).collect())
}

pub async fn commit_of(dir: &Path, rev: &str) -> Result<String, String> {
    git(dir, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).await.map_err(|_| format!("{rev} does not name a commit"))
}

/// What HEAD is: `(commit, branch or empty when detached)`.
pub async fn head(dir: &Path) -> Result<(String, String), String> {
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await.unwrap_or_default();
    Ok((commit_of(dir, "HEAD").await?, branch))
}

pub async fn branch_exists(repo: &Path, branch: &str) -> bool {
    git(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).await.is_ok()
}

/// The branch pull requests target on `remote`, from the remote's HEAD.
pub async fn remote_default_branch(repo: &Path, remote: &str) -> Option<String> {
    let full = git(repo, &["symbolic-ref", "--quiet", "--short", &format!("refs/remotes/{remote}/HEAD")]).await.ok()?;
    full.strip_prefix(&format!("{remote}/")).map(str::to_string).filter(|b| !b.is_empty())
}

/// Every ref and what it points at. Compared before and after the untrusted steps: nothing but
/// the runner may move a branch or create a tag.
pub async fn refs(repo: &Path) -> Result<String, String> {
    git(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]).await
}

/// The parts of the git directory that decide what the runner's own git commands execute:
/// the configuration and the hook programs.
pub fn control_files(common_dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = vec![("config".to_string(), std::fs::read(common_dir.join("config")).unwrap_or_default())];
    let mut hooks: Vec<_> = std::fs::read_dir(common_dir.join("hooks")).into_iter().flatten().flatten().collect();
    hooks.sort_by_key(|e| e.file_name());
    for entry in hooks {
        out.push((format!("hooks/{}", entry.file_name().to_string_lossy()), std::fs::read(entry.path()).unwrap_or_default()));
    }
    out
}

pub async fn worktree_add(repo: &Path, path: &Path, branch: &str, base_commit: &str) -> Result<(), String> {
    git(repo, &["worktree", "add", "--quiet", "-b", branch, &path.to_string_lossy(), base_commit]).await.map(drop)
}

/// Removes the worktree (with whatever is in it) and forgets it. Errors are returned so the
/// caller can say what, if anything, is left on disk.
pub async fn worktree_remove(repo: &Path, path: &Path) -> Result<(), String> {
    let mut removed = git(repo, &["worktree", "remove", "--force", &path.to_string_lossy()]).await.map(drop);
    if removed.is_err() && path.exists() {
        // git refuses a worktree whose own `.git` link was damaged; the directory still has to go.
        removed = std::fs::remove_dir_all(path).map_err(|e| format!("cannot remove {}: {e}", path.display()));
    }
    let _ = git(repo, &["worktree", "prune"]).await;
    removed
}

pub async fn branch_delete(repo: &Path, branch: &str) -> Result<(), String> {
    git(repo, &["branch", "-D", "--quiet", branch]).await.map(drop)
}

/// Stages everything the agent did (ignored files stay out) and returns the staged change set
/// as raw + numstat output, together with the tree it amounts to.
pub async fn stage_all(worktree: &Path) -> Result<(Vec<u8>, Vec<u8>, String), String> {
    git(worktree, &["add", "--all"]).await?;
    let raw = git_with(worktree, &["diff", "--cached", "--raw", "-z", "--no-renames", "--no-abbrev", "--no-ext-diff", "--no-textconv", "HEAD"], LOCAL_TIMEOUT)
        .await?;
    let numstat = git_with(worktree, &["diff", "--cached", "--numstat", "-z", "--no-renames", "--no-ext-diff", "--no-textconv", "HEAD"], LOCAL_TIMEOUT).await?;
    Ok((raw, numstat, staged_tree(worktree).await?))
}

/// The tree object of the index: identifies exactly what a commit would contain.
pub async fn staged_tree(worktree: &Path) -> Result<String, String> {
    git(worktree, &["write-tree"]).await
}

pub async fn staged_diff_stat(worktree: &Path) -> String {
    git(worktree, &["diff", "--cached", "--stat", "--no-ext-diff", "--no-textconv", "HEAD"]).await.unwrap_or_default()
}

/// Commits the index as it is. Returns the new commit.
pub async fn commit(worktree: &Path, message: &str) -> Result<String, String> {
    git(worktree, &["commit", "--quiet", "--no-verify", "-m", message]).await?;
    commit_of(worktree, "HEAD").await
}

/// Why `branch` may not be pushed, if there is a reason. The runner only ever pushes the branch
/// it created under its own prefix; this is the last check before the network.
pub fn push_refusal(branch: &str, prefix: &str, default_branch: Option<&str>) -> Option<String> {
    const WELL_KNOWN: &[&str] = &["main", "master", "develop", "trunk", "production", "release"];
    if !branch.starts_with(prefix) || branch.len() == prefix.len() {
        return Some(format!("{branch} is not a branch the runner created (prefix {prefix})"));
    }
    if default_branch == Some(branch) || WELL_KNOWN.contains(&branch) {
        return Some(format!("{branch} is the default or a long-lived branch"));
    }
    if branch.starts_with('-') || branch.starts_with('+') || branch.contains(':') || branch.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some(format!("{branch:?} is not a plain branch name"));
    }
    None
}

/// Creates the branch on the remote. A plain refspec without `+`: if the branch already exists
/// there with other commits, git refuses and so does the runner.
pub async fn push(repo: &Path, remote: &str, branch: &str, prefix: &str, default_branch: Option<&str>) -> Result<(), String> {
    if let Some(why) = push_refusal(branch, prefix, default_branch) {
        return Err(format!("refusing to push: {why}"));
    }
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    git_with(repo, &["push", "--quiet", "--no-verify", remote, &refspec], REMOTE_TIMEOUT).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_runners_own_branch_is_ever_pushed() {
        assert_eq!(push_refusal("argus/fix-7-abcd1234", "argus/fix-", Some("main")), None);
        for (branch, prefix, default) in [
            ("main", "argus/fix-", Some("main")),
            ("feature/x", "argus/fix-", Some("main")),
            ("argus/fix-", "argus/fix-", Some("main")),
            // A repository whose default branch lives under the prefix, and a prefix chosen badly.
            ("argus/fix-7", "argus/fix-", Some("argus/fix-7")),
            ("main", "ma", None),
            ("master", "mas", Some("main")),
            ("argus/fix-7:refs/heads/main", "argus/fix-", Some("main")),
            ("argus/fix-7 --force", "argus/fix-", Some("main")),
        ] {
            assert!(push_refusal(branch, prefix, default).is_some(), "{branch} would be pushed");
        }
    }
}
