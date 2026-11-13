//! Which paths an agent's change may touch, and how large the change may be. Pure: the input
//! is the staged change set as git reports it, the output is "acceptable" or the first reason
//! it is not. Nothing is committed that did not pass through here.

use std::fmt;

/// Refused whatever the configuration allows. These are the files through which a change stops
/// being "a patch somebody reviews" and becomes code that runs with more authority than the
/// patch: CI definitions (run with the repository's secrets when the branch is pushed), git
/// plumbing, and the runner's own limits.
pub const ALWAYS_DENIED: &[&str] = &[
    ".git",
    ".git/**",
    "**/.git",
    "**/.git/**",
    ".github/**",
    ".gitlab/**",
    ".gitlab-ci.yml",
    ".circleci/**",
    ".buildkite/**",
    "Jenkinsfile",
    "azure-pipelines.yml",
    "bitbucket-pipelines.yml",
    ".gitmodules",
    ".gitattributes",
    "**/.gitattributes",
    ".husky/**",
    "argus-fix.toml",
    "**/argus-fix.toml",
];

/// A pattern is a relative path of `/`-separated segments. `*` and `?` match inside one
/// segment, a segment `**` matches any number of segments (including none).
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains('\\') {
        return Err("must be a relative path with / separators".into());
    }
    for segment in pattern.split('/') {
        match segment {
            "" => return Err("contains an empty segment".into()),
            "." | ".." => return Err("must not contain . or .. segments".into()),
            s if s.contains("**") && s != "**" => return Err("** must be a whole segment".into()),
            _ => {}
        }
    }
    Ok(())
}

fn segment_matches(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => segment_matches(&pattern[1..], text) || (!text.is_empty() && segment_matches(pattern, &text[1..])),
        (Some(b'?'), Some(_)) => segment_matches(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) if p == t => segment_matches(&pattern[1..], &text[1..]),
        _ => false,
    }
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.first() {
        None => path.is_empty(),
        Some(&"**") => (0..=path.len()).any(|skip| segments_match(&pattern[1..], &path[skip..])),
        Some(p) => !path.is_empty() && segment_matches(p.as_bytes(), path[0].as_bytes()) && segments_match(&pattern[1..], &path[1..]),
    }
}

/// Case-sensitive match of a repository-relative path against one pattern.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    segments_match(&pattern, &path)
}

/// One staged path, as `git diff --cached --raw` and `--numstat` report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// git status letter: A, M, D, T.
    pub status: char,
    /// File mode after the change (`000000` for a deletion).
    pub new_mode: String,
    /// `None` for a binary file.
    pub lines: Option<(usize, usize)>,
}

pub struct Policy<'a> {
    pub allowed: &'a [String],
    pub denied: &'a [String],
    pub max_files: usize,
    pub max_lines: usize,
    pub allow_binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    NoChanges,
    PathNotAllowed(String),
    PathDenied {
        path: String,
        pattern: String,
    },
    UnsafePath(String),
    /// A symbolic link or a submodule: either can make a later step act outside the worktree.
    SpecialFile {
        path: String,
        kind: &'static str,
    },
    Binary(String),
    TooManyFiles {
        files: usize,
        max: usize,
    },
    TooManyLines {
        lines: usize,
        max: usize,
    },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Violation::NoChanges => write!(f, "the agent reported a change but the worktree is unchanged"),
            Violation::PathNotAllowed(p) => write!(f, "{p} is outside [limits] allowed_paths"),
            Violation::PathDenied { path, pattern } => write!(f, "{path} matches the denied pattern {pattern}"),
            Violation::UnsafePath(p) => write!(f, "{p:?} is not a plain repository-relative path"),
            Violation::SpecialFile { path, kind } => write!(f, "{path} is a {kind}; the runner does not commit those"),
            Violation::Binary(p) => write!(f, "{p} is a binary file ([limits] allow_binary is false)"),
            Violation::TooManyFiles { files, max } => write!(f, "{files} files changed, the limit is {max}"),
            Violation::TooManyLines { lines, max } => write!(f, "{lines} lines changed, the limit is {max}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub files: usize,
    pub lines_added: usize,
    pub lines_deleted: usize,
}

/// Checks a change set against the policy. Paths first (a forbidden path is the more serious
/// finding), then size.
pub fn check(changes: &[Change], policy: &Policy<'_>) -> Result<Stats, Violation> {
    if changes.is_empty() {
        return Err(Violation::NoChanges);
    }
    for c in changes {
        let p = c.path.as_str();
        if p.is_empty()
            || p.starts_with('/')
            || p.contains('\\')
            || p.chars().any(char::is_control)
            || p.split('/').any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(Violation::UnsafePath(p.to_string()));
        }
        if let Some(pattern) = ALWAYS_DENIED.iter().copied().chain(policy.denied.iter().map(String::as_str)).find(|pat| glob_match(pat, p)) {
            return Err(Violation::PathDenied { path: p.to_string(), pattern: pattern.to_string() });
        }
        if !policy.allowed.iter().any(|pat| glob_match(pat, p)) {
            return Err(Violation::PathNotAllowed(p.to_string()));
        }
        match c.new_mode.as_str() {
            "120000" => return Err(Violation::SpecialFile { path: p.to_string(), kind: "symbolic link" }),
            "160000" => return Err(Violation::SpecialFile { path: p.to_string(), kind: "submodule" }),
            _ => {}
        }
        if c.lines.is_none() && !policy.allow_binary {
            return Err(Violation::Binary(p.to_string()));
        }
    }
    let stats = Stats {
        files: changes.len(),
        lines_added: changes.iter().filter_map(|c| c.lines).map(|l| l.0).sum(),
        lines_deleted: changes.iter().filter_map(|c| c.lines).map(|l| l.1).sum(),
    };
    if stats.files > policy.max_files {
        return Err(Violation::TooManyFiles { files: stats.files, max: policy.max_files });
    }
    let lines = stats.lines_added + stats.lines_deleted;
    if lines > policy.max_lines {
        return Err(Violation::TooManyLines { lines, max: policy.max_lines });
    }
    Ok(stats)
}

/// Parses `git diff --cached --raw -z --no-renames --no-abbrev` joined with
/// `git diff --cached --numstat -z --no-renames`.
pub fn parse_changes(raw: &[u8], numstat: &[u8]) -> Result<Vec<Change>, String> {
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| "git reported a path that is not UTF-8".to_string());
    let mut lines = std::collections::HashMap::new();
    for record in numstat.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = text(record)?;
        let mut parts = record.splitn(3, '\t');
        let (added, deleted, path) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().ok_or("unexpected numstat record")?);
        lines.insert(path.to_string(), added.parse::<usize>().ok().zip(deleted.parse::<usize>().ok()));
    }
    let mut out = Vec::new();
    let mut fields = raw.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(meta) = fields.next() {
        let meta = text(meta)?;
        let path = text(fields.next().ok_or("raw diff record without a path")?)?;
        // ":<old mode> <new mode> <old sha> <new sha> <status>"
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let (new_mode, status) = match parts.as_slice() {
            [_, new_mode, _, _, status] => (new_mode.to_string(), status.chars().next().unwrap_or('?')),
            _ => return Err(format!("unexpected raw diff record {meta:?}")),
        };
        // A path numstat does not list has no countable lines: treat it like a binary.
        let counted = lines.get(&path).copied().flatten();
        out.push(Change { path, status, new_mode, lines: counted });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, added: usize, deleted: usize) -> Change {
        Change { path: path.into(), status: 'M', new_mode: "100644".into(), lines: Some((added, deleted)) }
    }

    fn policy<'a>(allowed: &'a [String], denied: &'a [String]) -> Policy<'a> {
        Policy { allowed, denied, max_files: 3, max_lines: 50, allow_binary: false }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn globs_match_whole_paths_segment_by_segment() {
        for (pattern, path, expected) in [
            ("src/**", "src/a.rs", true),
            ("src/**", "src/a/b/c.rs", true),
            ("src/**", "src", true),
            ("src/**", "srcx/a.rs", false),
            ("src/*.rs", "src/a.rs", true),
            ("src/*.rs", "src/a/b.rs", false),
            ("**/*.test.ts", "a/b/c.test.ts", true),
            ("**/*.test.ts", "c.test.ts", true),
            ("**/*.test.ts", "c.test.tsx", false),
            ("src/**/mod.rs", "src/mod.rs", true),
            ("src/**/mod.rs", "src/a/b/mod.rs", true),
            ("src/?.rs", "src/a.rs", true),
            ("src/?.rs", "src/ab.rs", false),
            ("*", "a/b", false),
            ("Src/**", "src/a.rs", false),
            (".github/**", ".github/workflows/ci.yml", true),
        ] {
            assert_eq!(glob_match(pattern, path), expected, "{pattern} vs {path}");
        }
        assert!(check_pattern("src/**/*.rs").is_ok());
        for bad in ["", "/etc/**", "../x", "src/**x", "a//b", "a\\b", "./a"] {
            assert!(check_pattern(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_change_must_stay_inside_the_allow_list() {
        let (allowed, denied) = (strings(&["src/**", "tests/**"]), strings(&["src/generated/**"]));
        let p = policy(&allowed, &denied);
        assert_eq!(check(&[change("src/a.rs", 3, 1), change("tests/a.rs", 10, 0)], &p), Ok(Stats { files: 2, lines_added: 13, lines_deleted: 1 }));
        assert_eq!(check(&[change("src/a.rs", 1, 0), change("README.md", 1, 0)], &p), Err(Violation::PathNotAllowed("README.md".into())));
        assert_eq!(
            check(&[change("src/generated/api.rs", 1, 0)], &p),
            Err(Violation::PathDenied { path: "src/generated/api.rs".into(), pattern: "src/generated/**".into() })
        );
        assert_eq!(check(&[], &p), Err(Violation::NoChanges));
        for unsafe_path in ["../outside", "/etc/passwd", "src/../../x", "src//a", "src/a\nb"] {
            assert_eq!(check(&[change(unsafe_path, 1, 0)], &p), Err(Violation::UnsafePath(unsafe_path.into())), "{unsafe_path:?}");
        }
    }

    #[test]
    fn ci_git_plumbing_and_the_runner_config_cannot_be_allow_listed() {
        let everything = strings(&["**"]);
        let p = policy(&everything, &[]);
        for path in [
            ".github/workflows/ci.yml",
            ".gitlab-ci.yml",
            ".gitmodules",
            ".gitattributes",
            "sub/.gitattributes",
            ".husky/pre-commit",
            "argus-fix.toml",
            "tools/argus-fix.toml",
            "vendor/x/.git/config",
            ".circleci/config.yml",
        ] {
            assert!(matches!(check(&[change(path, 1, 0)], &p), Err(Violation::PathDenied { .. })), "{path} was accepted");
        }
        assert!(check(&[change("src/main.rs", 1, 0)], &p).is_ok());
    }

    #[test]
    fn size_links_and_binaries_are_bounded() {
        let allowed = strings(&["src/**"]);
        let p = policy(&allowed, &[]);
        let four: Vec<Change> = (0..4).map(|n| change(&format!("src/{n}.rs"), 1, 0)).collect();
        assert_eq!(check(&four, &p), Err(Violation::TooManyFiles { files: 4, max: 3 }));
        assert_eq!(check(&[change("src/a.rs", 30, 21)], &p), Err(Violation::TooManyLines { lines: 51, max: 50 }));
        assert!(check(&[change("src/a.rs", 30, 20)], &p).is_ok());
        // A deletion is a change like any other.
        let deletion = Change { path: "src/a.rs".into(), status: 'D', new_mode: "000000".into(), lines: Some((0, 60)) };
        assert_eq!(check(&[deletion], &p), Err(Violation::TooManyLines { lines: 60, max: 50 }));

        let link = Change { path: "src/link".into(), status: 'A', new_mode: "120000".into(), lines: Some((1, 0)) };
        assert_eq!(check(&[link], &p), Err(Violation::SpecialFile { path: "src/link".into(), kind: "symbolic link" }));
        let module = Change { path: "src/dep".into(), status: 'A', new_mode: "160000".into(), lines: Some((1, 0)) };
        assert!(matches!(check(&[module], &p), Err(Violation::SpecialFile { kind: "submodule", .. })));
        let binary = Change { path: "src/blob.bin".into(), status: 'A', new_mode: "100644".into(), lines: None };
        assert_eq!(check(std::slice::from_ref(&binary), &p), Err(Violation::Binary("src/blob.bin".into())));
        assert!(check(&[binary], &Policy { allow_binary: true, ..policy(&allowed, &[]) }).is_ok());
    }

    #[test]
    fn git_output_is_parsed_with_modes_and_line_counts() {
        let raw = b":100644 100644 aaaa bbbb M\0src/a.rs\0:000000 120000 0000 cccc A\0src/link\0:100644 000000 dddd 0000 D\0old name.txt\0";
        let numstat = b"3\t1\tsrc/a.rs\x001\t0\tsrc/link\x000\t9\told name.txt\0";
        let changes = parse_changes(raw, numstat).unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0], change("src/a.rs", 3, 1));
        assert_eq!((changes[1].new_mode.as_str(), changes[1].status), ("120000", 'A'));
        assert_eq!((changes[2].path.as_str(), changes[2].status, changes[2].lines), ("old name.txt", 'D', Some((0, 9))));
        let binary = parse_changes(b":000000 100644 0000 eeee A\0img.png\0", b"-\t-\timg.png\0").unwrap();
        assert_eq!(binary[0].lines, None);
        assert!(parse_changes(b":100644 100644 aaaa bbbb M\0", b"").is_err());
    }
}
