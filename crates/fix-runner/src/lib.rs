//! `argus-fix-runner`: runs a coding agent on an Argus handoff, in the customer's own checkout
//! and with the customer's own credentials (P4 E2, docs/adr/0010, docs/fix-runner.md).
//!
//! The Argus server never holds repository credentials and never changes code. This program is
//! the other half: it runs where the code is, takes the handoff document for an issue, lets a
//! configured agent command work in a throw-away git worktree, and only if the change stays
//! within the configured limits and the project's tests pass does it commit — on a new branch,
//! optionally pushed and opened as a DRAFT pull request. It never merges, never force-pushes,
//! never pushes to the default branch.
//!
//! Unix only: process groups and the sandboxes it relies on do not exist elsewhere.

pub mod adapter;
pub mod argus;
pub mod config;
pub mod exec;
pub mod git;
pub mod paths;
pub mod poll;
pub mod run;

/// Shaping of text that came from an application, a model or an agent before it is put into a
/// log line, a commit message or a pull request.
pub mod text {
    /// One line, no control characters, at most `max` characters.
    pub fn one_line(text: &str, max: usize) -> String {
        let flat: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.chars().count() <= max { flat } else { format!("{}…", flat.chars().take(max.saturating_sub(1)).collect::<String>()) }
    }

    pub fn clip(text: &str, max: usize) -> String {
        if text.chars().count() <= max { text.to_string() } else { format!("{}…", text.chars().take(max.saturating_sub(1)).collect::<String>()) }
    }

    pub fn indent(text: &str) -> String {
        text.lines().map(|l| format!("    | {l}")).collect::<Vec<_>>().join("\n")
    }

    /// A Markdown code block the text cannot close: the fence is longer than any backtick run
    /// inside it.
    pub fn fenced(text: &str) -> String {
        let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        format!("{fence}text\n{}\n{fence}\n", text.trim_end_matches('\n'))
    }

    /// Safe as a single path component.
    pub fn file_name(text: &str) -> String {
        text.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).take(80).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn hostile_text_stays_text() {
            assert_eq!(one_line("a\n\n# b\tc\u{7}", 20), "a # b c");
            assert_eq!(one_line(&"x".repeat(50), 10).chars().count(), 10);
            let block = fenced("before\n```\n# heading\n````\nafter");
            assert!(block.starts_with("`````text\n") && block.ends_with("\n`````\n"));
            assert_eq!(file_name("argus/fix-7 ../x"), "argus_fix-7_.._x");
        }
    }
}
