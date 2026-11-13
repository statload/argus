//! CODEOWNERS matching. The build parses the file and uploads its rules in file order; this
//! decides which rule owns a path. GitHub's semantics (gitignore-like patterns, the **last**
//! matching rule wins, a rule without owners makes the path unowned). Owners are opaque
//! strings: Argus resolves no user, team or address.

use argus_storage_postgres::commits::OwnerRule;

/// `*` and `?` inside one path segment. Bounded backtracking: only the last `*` is retried.
fn segment_matches(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Matches pattern segments against path segments; `**` spans any number of directories.
/// `prefix_ok`: the pattern may end at a directory of the path (it owns everything below).
/// A table over (pattern position, path position) rather than recursion: a pattern made of
/// many `**` cannot make the match exponential.
fn segments_match(pattern: &[&str], path: &[&str], prefix_ok: bool) -> bool {
    let (p, n) = (pattern.len(), path.len());
    // `rest[j]`: the pattern from the current position on matches `path[j..]`.
    let mut rest: Vec<bool> = (0..=n).map(|j| j == n || prefix_ok).collect();
    for i in (0..p).rev() {
        let mut row = vec![false; n + 1];
        for j in (0..=n).rev() {
            row[j] = if pattern[i] == "**" { rest[j] || (j < n && row[j + 1]) } else { j < n && segment_matches(pattern[i], path[j]) && rest[j + 1] };
        }
        rest = row;
    }
    rest[0]
}

/// Whether one CODEOWNERS pattern matches a repository-relative path (`/` separated).
pub fn pattern_matches(pattern: &str, path: &str) -> bool {
    let path: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if path.is_empty() {
        return false;
    }
    let directory_only = pattern.ends_with('/');
    let trimmed = pattern.trim_end_matches('/');
    // A slash anywhere but at the end anchors the pattern to the repository root.
    let anchored = trimmed.contains('/');
    let mut segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return false;
    }
    if !anchored {
        segments.insert(0, "**");
    }
    // `docs/*` owns the files directly in docs/, not what is below its subdirectories; every
    // other pattern that matches a directory owns everything inside it.
    let direct_children_only = !directory_only && segments.len() > 1 && segments.last() == Some(&"*");
    if directory_only {
        // The pattern names a directory: the path must be strictly below it.
        return (1..path.len()).any(|cut| segments_match(&segments, &path[..cut], false));
    }
    segments_match(&segments, &path, !direct_children_only)
}

/// The rule that owns `path`: the last one that matches. `None`: no rule matches.
pub fn owner_of<'a>(rules: &'a [OwnerRule], path: &str) -> Option<&'a OwnerRule> {
    rules.iter().rev().find(|r| pattern_matches(&r.pattern, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, owners: &[&str]) -> OwnerRule {
        OwnerRule { pattern: pattern.into(), owners: owners.iter().map(|o| o.to_string()).collect(), line: None }
    }

    #[test]
    fn patterns_follow_the_codeowners_rules() {
        let yes = [
            ("*", "a/b/c.ts"),
            ("*.ts", "c.ts"),
            ("*.ts", "src/deep/c.ts"),
            ("/build/logs/", "build/logs/x.log"),
            ("/build/logs/", "build/logs/deep/x.log"),
            ("docs/*", "docs/readme.md"),
            ("apps/", "apps/web/page.tsx"),
            ("apps/", "packages/apps/web/page.tsx"),
            ("/apps/web", "apps/web/src/page.tsx"),
            ("/apps/web", "apps/web"),
            ("**/logs", "a/b/logs/x.log"),
            ("**/logs", "logs/x.log"),
            ("src/**/test.ts", "src/test.ts"),
            ("src/**/test.ts", "src/a/b/test.ts"),
            ("/src/**", "src/a/b.ts"),
            ("offer?.ts", "src/offer1.ts"),
            ("src/of*r.ts", "src/offer.ts"),
            ("Makefile", "tools/Makefile"),
        ];
        for (pattern, path) in yes {
            assert!(pattern_matches(pattern, path), "{pattern} should match {path}");
        }
        let no = [
            ("*.ts", "c.tsx"),
            ("/build/logs/", "other/build/logs/x.log"),
            ("docs/*", "docs/build/troubleshooting.md"),
            ("docs/*", "other/docs/readme.md"),
            ("/apps/web", "apps/website/page.tsx"),
            ("/apps/web", "packages/apps/web/page.tsx"),
            ("apps/", "apps"),
            ("src/**/test.ts", "lib/test.ts"),
            ("offer?.ts", "src/offer.ts"),
            ("src/*.ts", "src/a/b.ts"),
            ("/", "a.ts"),
        ];
        for (pattern, path) in no {
            assert!(!pattern_matches(pattern, path), "{pattern} should not match {path}");
        }
    }

    #[test]
    fn the_last_matching_rule_wins_and_can_leave_a_path_unowned() {
        let rules = [
            rule("*", &["@org/everyone"]),
            rule("*.ts", &["@org/web"]),
            rule("/src/payments/", &["@org/payments", "lead@example.com"]),
            rule("/src/payments/generated/", &[]),
        ];
        assert_eq!(owner_of(&rules, "README.md").unwrap().owners, ["@org/everyone"]);
        assert_eq!(owner_of(&rules, "src/app.ts").unwrap().owners, ["@org/web"]);
        // More specific rules come later in the file and override `*.ts`.
        assert_eq!(owner_of(&rules, "src/payments/charge.ts").unwrap().owners, ["@org/payments", "lead@example.com"]);
        assert!(owner_of(&rules, "src/payments/generated/api.ts").unwrap().owners.is_empty());
        // Order is the only precedence: the same rules reversed give the catch-all the last word.
        let reversed: Vec<OwnerRule> = rules.iter().rev().cloned().collect();
        assert_eq!(owner_of(&reversed, "src/payments/charge.ts").unwrap().owners, ["@org/everyone"]);
        assert!(owner_of(&[rule("/docs/", &["@docs"])], "src/a.ts").is_none());
    }

    #[test]
    fn hostile_patterns_terminate() {
        let pattern = format!("{}b", "*a".repeat(40));
        assert!(!pattern_matches(&pattern, &"a".repeat(400)));
        let deep = ["**"; 12].join("/");
        assert!(pattern_matches(&deep, &["d"; 30].join("/")));
    }
}
