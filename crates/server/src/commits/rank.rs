//! Which commits of a range touched the failing path, and how directly. Pure: no database.
//!
//! A commit's hunks are line ranges in *that commit's* version of a file. A stack frame's line
//! is a line of the *failing build*. Between the two, later commits insert and remove lines and
//! rename files, so a range is first carried forward to the failing build through the diff of
//! every commit in between (`Graph::route`), and only then compared with the frame. Where that
//! is not possible (a diff was not uploaded, or was cut), the commit can still be shown to
//! have changed the file — never the line.
//!
//! Strength is an ordinal label with its evidence, not a probability:
//! `line_overlap` > `function_overlap` > `file_overlap` > `in_range_only`.

use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

/// "Same function" where the function's extent is NOT known: a change this close to the
/// frame's line is reported as `function_overlap` with `function_basis: line_proximity`. Twenty
/// lines is about one screen of code around the frame. Where symbolication read the extent of
/// the enclosing function from the original source (`context.function_lines`, JavaScript /
/// TypeScript with `sourcesContent`), that extent decides instead (`function_extent`): a change
/// inside it is `function_overlap` however far from the line, a change outside it is not, however
/// close (docs/adr/0036).
pub const PROXIMITY_LINES: u32 = 20;

/// What a `function_overlap` rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FunctionBasis {
    /// The changed lines are inside the enclosing function, whose lines the original source gave.
    Extent,
    /// The function's extent is unknown; the changed lines are within `PROXIMITY_LINES`.
    Proximity,
}

impl FunctionBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            FunctionBasis::Extent => "function_extent",
            FunctionBasis::Proximity => "line_proximity",
        }
    }
}
pub const MAX_FRAMES: usize = 30;
pub const MAX_EVIDENCE_PER_COMMIT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strength {
    LineOverlap,
    FunctionOverlap,
    FileOverlap,
    InRangeOnly,
}

impl Strength {
    pub fn as_str(self) -> &'static str {
        match self {
            Strength::LineOverlap => "line_overlap",
            Strength::FunctionOverlap => "function_overlap",
            Strength::FileOverlap => "file_overlap",
            Strength::InRangeOnly => "in_range_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl Change {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "added" => Change::Added,
            "modified" => Change::Modified,
            "deleted" => Change::Deleted,
            "renamed" => Change::Renamed,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Change::Added => "added",
            Change::Modified => "modified",
            Change::Deleted => "deleted",
            Change::Renamed => "renamed",
        }
    }
}

/// One hunk of a diff with no context lines: `new_count` lines starting at `new_start` replaced
/// `old_count` lines starting at `old_start`. A count of zero is a pure insertion / deletion
/// *after* that line, as in `git diff -U0`. `old` is absent for the combined diff of a merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hunk {
    pub new_start: u32,
    pub new_count: u32,
    pub old: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub change: Change,
    pub hunks: Vec<Hunk>,
    /// False for a binary file or a hunk list the build cut: the file changed, where is unknown.
    pub hunks_known: bool,
}

/// The diff of a commit against one of its parents.
#[derive(Debug, Clone, Default)]
pub struct Diff {
    pub files: Vec<FileChange>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub sha: String,
    pub parents: Vec<String>,
    /// What the commit itself changed: its diff for an ordinary commit, the combined diff
    /// (conflict resolutions) for a merge.
    pub own: Diff,
    /// Merges only: the diff against each parent, for carrying line numbers across the merge.
    pub parent_diffs: Vec<(String, Diff)>,
    /// The build could not compute the diff (edge of a shallow clone).
    pub diff_unavailable: bool,
}

fn file_of(v: &Value) -> Option<FileChange> {
    let mut hunks: Vec<Hunk> = v["hunks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|h| {
            let n: Vec<u32> = h.as_array()?.iter().filter_map(|x| x.as_u64().map(|x| x as u32)).collect();
            match n.as_slice() {
                [ns, nc] => Some(Hunk { new_start: *ns, new_count: *nc, old: None }),
                [ns, nc, os, oc] => Some(Hunk { new_start: *ns, new_count: *nc, old: Some((*os, *oc)) }),
                _ => None,
            }
        })
        .collect();
    // Carrying a line walks the hunks in file order; git writes them so, an upload need not.
    hunks.sort_by_key(|h| (h.old.map_or(h.new_start, |o| o.0), h.new_start));
    Some(FileChange {
        path: v["path"].as_str()?.to_string(),
        old_path: v["old_path"].as_str().map(str::to_string),
        change: Change::parse(v["change"].as_str()?)?,
        hunks,
        hunks_known: v["hunks_truncated"] != true && v["binary"] != true,
    })
}

fn diff_of(files: &Value, truncated: bool) -> Diff {
    Diff { files: files.as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(file_of).collect(), truncated }
}

impl Commit {
    /// From the stored (validated) upload.
    pub fn from_stored(c: &argus_storage_postgres::commits::Commit) -> Self {
        let parent_diffs = c
            .parent_diffs
            .as_ref()
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|d| d["unavailable"].is_null())
            .filter_map(|d| Some((d["parent"].as_str()?.to_string(), diff_of(&d["files"], d["files_truncated"] == true))))
            .collect();
        Commit {
            sha: c.sha.clone(),
            parents: c.parents.clone(),
            own: diff_of(&c.files, c.files_truncated),
            parent_diffs,
            diff_unavailable: c.diff_unavailable.is_some(),
        }
    }

    /// The diff that turns `parent`'s tree into this commit's, if the build sent it.
    fn edge_from(&self, parent: &str) -> Option<&Diff> {
        if self.diff_unavailable {
            return None;
        }
        match self.parents.len() {
            0 | 1 => Some(&self.own),
            _ => self.parent_diffs.iter().find(|(p, _)| p == parent).map(|(_, d)| d),
        }
    }
}

/// One usable in-app stack frame. `rank` 0 is the failure site; larger is further up the stack.
#[derive(Debug, Clone)]
pub struct Frame {
    pub reference: String,
    pub file: String,
    pub line: Option<u32>,
    pub function: Option<String>,
    /// `resolved` (through an artifact of the build) or `as_reported` (by the runtime).
    pub resolution: &'static str,
    pub rank: usize,
    /// The enclosing function's lines in the failing build's source, when symbolication could
    /// read them (`context.function_lines`).
    pub function_lines: Option<Span>,
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

/// Removes bundler schemes and leading `./` from a frame's file. Frames resolved through a
/// source map are already cleaned at symbolication; this covers the other producers.
pub fn clean_frame_path(file: &str) -> String {
    let mut s = file;
    for scheme in ["app:///", "webpack:///", "file://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest;
            break;
        }
    }
    let absolute = s.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            // A relative path that climbs out of its root cannot be anchored: keep the tail.
            ".." => {
                out.pop();
            }
            seg => out.push(seg),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, out.join("/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PathMatch {
    /// The repository path is the build's path prefix + the frame's path.
    Prefix,
    /// The frame's path is the repository path as it is.
    Exact,
    /// One is a suffix of the other at a directory boundary (absolute runtime paths, a missing
    /// or wrong path prefix). Weaker: two files can share a suffix.
    Suffix,
}

impl PathMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            PathMatch::Prefix => "path_prefix",
            PathMatch::Exact => "exact",
            PathMatch::Suffix => "suffix",
        }
    }
}

/// How a (cleaned) frame path corresponds to a repository path, if at all.
pub fn match_path(frame_path: &str, path_prefix: &str, repo_path: &str) -> Option<PathMatch> {
    if frame_path.is_empty() || repo_path.is_empty() {
        return None;
    }
    let relative = !frame_path.starts_with('/');
    if relative && !path_prefix.is_empty() && repo_path.strip_prefix(path_prefix).and_then(|r| r.strip_prefix('/')) == Some(frame_path) {
        return Some(PathMatch::Prefix);
    }
    if relative && repo_path == frame_path {
        return Some(if path_prefix.is_empty() { PathMatch::Prefix } else { PathMatch::Exact });
    }
    let ends = |long: &str, short: &str| {
        short.contains('/') && long.len() > short.len() && long.ends_with(short) && long.as_bytes()[long.len() - short.len() - 1] == b'/'
    };
    let frame_tail = frame_path.trim_start_matches('/');
    (ends(frame_tail, repo_path) || ends(repo_path, frame_tail)).then_some(PathMatch::Suffix)
}

// ---------------------------------------------------------------------------------------------
// Carrying line ranges to the failing build
// ---------------------------------------------------------------------------------------------

/// Where a line of the old version is in the new one.
enum Moved {
    To(u32),
    /// A hunk replaced the line: it is somewhere in these new lines (or gone, when `end < start`).
    Rewritten {
        start: u32,
        end: u32,
    },
}

fn move_line(line: u32, hunks: &[Hunk]) -> Option<Moved> {
    let mut delta: i64 = 0;
    for h in hunks {
        let (old_start, old_count) = h.old?;
        // An insertion (`old_count == 0`) sits after `old_start`: it moves the lines behind it.
        let first_affected = if old_count == 0 { old_start + 1 } else { old_start };
        if line < first_affected {
            break;
        }
        if old_count > 0 && line < old_start + old_count {
            return Some(if h.new_count == 0 {
                Moved::Rewritten { start: h.new_start + 1, end: h.new_start }
            } else {
                Moved::Rewritten { start: h.new_start, end: h.new_start + h.new_count - 1 }
            });
        }
        delta += i64::from(h.new_count) - i64::from(old_count);
    }
    Some(Moved::To((i64::from(line) + delta).max(1) as u32))
}

/// A range of lines, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    fn contains(self, line: u32) -> bool {
        self.start <= line && line <= self.end
    }
}

/// Where a span of the old version is in the new one. `Ok(None)`: a later hunk deleted all of
/// it. `Err`: the hunks carry no old side (never the case for a diff against a parent).
fn move_span(span: Span, hunks: &[Hunk]) -> Result<Option<Span>, ()> {
    // An end that a later hunk rewrote lands on that hunk's new lines; one that it deleted lands
    // on the first line after (start) / the last line before (end) the gap.
    let start = match move_line(span.start, hunks).ok_or(())? {
        Moved::To(l) => l,
        Moved::Rewritten { start, .. } => start,
    };
    let end = match move_line(span.end, hunks).ok_or(())? {
        Moved::To(l) => l,
        Moved::Rewritten { end, .. } => end,
    };
    // Nothing between the two: every line of the span was deleted.
    Ok((end >= start && end >= 1).then_some(Span { start: start.max(1), end }))
}

/// The new lines of every hunk that rewrote, or was inserted inside, `span` of the old version.
fn rewrites_of(span: Span, hunks: &[Hunk]) -> impl Iterator<Item = Span> + '_ {
    hunks.iter().filter_map(move |h| {
        let (old_start, old_count) = h.old?;
        let touches = if old_count > 0 { old_start <= span.end && old_start + old_count > span.start } else { old_start >= span.start && old_start < span.end };
        (touches && h.new_count > 0).then(|| Span { start: h.new_start, end: h.new_start + h.new_count - 1 })
    })
}

/// The lines of the commit's own version that a hunk covers. A pure deletion has no line of
/// its own: it is reported on the two lines it happened between.
fn span_of(h: &Hunk) -> Span {
    if h.new_count == 0 { Span { start: h.new_start.max(1), end: h.new_start + 1 } } else { Span { start: h.new_start, end: h.new_start + h.new_count - 1 } }
}

/// More rewritten pieces than this inside one hunk and the whole hunk counts as rewritten.
const MAX_REWRITES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detail {
    ChangedLines,
    /// The commit removed lines right at the frame's line.
    DeletedAdjacent,
    /// The commit added the whole file (or moved it without git detecting the rename).
    WholeFileAdded,
    /// The commit changed this line and a later commit in the range changed it again.
    Superseded,
}

impl Detail {
    fn as_str(self) -> &'static str {
        match self {
            Detail::ChangedLines => "changed_lines",
            Detail::DeletedAdjacent => "deleted_lines_adjacent",
            Detail::WholeFileAdded => "whole_file_added",
            Detail::Superseded => "changed_then_changed_again",
        }
    }
}

#[derive(Debug, Clone)]
struct Carried {
    /// `(new_start, new_count)` as the commit itself has it.
    hunk: (u32, u32),
    at_build: Span,
    /// Parts of `at_build` that later commits wrote: the commit changed them first, not last.
    rewritten: Vec<Span>,
    detail: Detail,
}

impl Carried {
    /// Through one later diff. `Ok(None)`: the lines no longer exist after it.
    fn through(self, hunks: &[Hunk]) -> Result<Option<Carried>, ()> {
        let Some(at_build) = move_span(self.at_build, hunks)? else { return Ok(None) };
        let mut rewritten: Vec<Span> = Vec::with_capacity(self.rewritten.len());
        for r in &self.rewritten {
            rewritten.extend(move_span(*r, hunks)?);
        }
        rewritten.extend(rewrites_of(self.at_build, hunks));
        if rewritten.len() > MAX_REWRITES {
            rewritten = vec![at_build];
        }
        Ok(Some(Carried { at_build, rewritten, ..self }))
    }
}

/// One file a commit changed, as the failing build sees it.
#[derive(Debug, Clone)]
struct Touch {
    path_in_commit: String,
    path_at_build: String,
    change: Change,
    /// `Err(why)`: the commit changed the file, where in the failing build's lines is unknown.
    lines: Result<Vec<Carried>, &'static str>,
}

const NO_ROUTE: &str = "the diffs between this commit and the failing build are incomplete, so its line numbers cannot be carried to the failing build";
const HUNKS_UNKNOWN: &str = "the build sent no line ranges for this file (binary, or more hunks than its limit)";
const LATER_UNKNOWN: &str = "a later commit changed this file and its line ranges were not sent (binary, cut, or beyond the build's file limit)";

pub struct Graph<'a> {
    commits: &'a [Commit],
    index: HashMap<&'a str, usize>,
    /// For each commit, the child through which its lines reach the failing build.
    route: Vec<Option<usize>>,
    head: Option<usize>,
}

impl<'a> Graph<'a> {
    /// `commits` in the order the builds listed them (newest first); `head_sha` is the commit the
    /// failing build was made from.
    pub fn new(commits: &'a [Commit], head_sha: &str) -> Self {
        let index: HashMap<&str, usize> = commits.iter().enumerate().map(|(n, c)| (c.sha.as_str(), n)).collect();
        let head = index.get(head_sha).copied();
        let mut route = vec![None; commits.len()];
        let mut queue: VecDeque<usize> = head.into_iter().collect();
        let mut seen = vec![false; commits.len()];
        if let Some(h) = head {
            seen[h] = true;
        }
        // Breadth first from the failing build: every commit gets the shortest chain of diffs.
        while let Some(child) = queue.pop_front() {
            for parent in &commits[child].parents {
                let Some(&p) = index.get(parent.as_str()) else { continue };
                if seen[p] || commits[child].edge_from(parent).is_none() {
                    continue;
                }
                seen[p] = true;
                route[p] = Some(child);
                queue.push_back(p);
            }
        }
        Graph { commits, index, route, head }
    }

    /// The files commit `n` changed, with paths and line ranges as of the failing build. Files
    /// the commit deleted, or that a later commit deleted, are not part of the failing build
    /// and are left out. A merge's own hunks (its combined diff) have no old side, but their new
    /// side is the merge's version of the file, which is carried forward like any other.
    fn touches(&self, n: usize) -> Vec<Touch> {
        let commit = &self.commits[n];
        let routed = self.head == Some(n) || self.route[n].is_some();
        commit
            .own
            .files
            .iter()
            .filter(|f| f.change != Change::Deleted)
            .filter_map(|f| {
                let mut path = f.path.clone();
                let mut lines: Result<Vec<Carried>, &'static str> = if !f.hunks_known {
                    Err(HUNKS_UNKNOWN)
                } else if !routed {
                    Err(NO_ROUTE)
                } else {
                    Ok(f.hunks
                        .iter()
                        .map(|h| Carried {
                            hunk: (h.new_start, h.new_count),
                            at_build: span_of(h),
                            rewritten: Vec::new(),
                            detail: if f.change == Change::Added {
                                Detail::WholeFileAdded
                            } else if h.new_count == 0 {
                                Detail::DeletedAdjacent
                            } else {
                                Detail::ChangedLines
                            },
                        })
                        .collect())
                };
                let mut at = n;
                while let Some(child) = self.route[at] {
                    let edge = self.commits[child].edge_from(&self.commits[at].sha)?;
                    let entry = edge.files.iter().find(|e| e.old_path.as_deref() == Some(path.as_str()) || (e.old_path.is_none() && e.path == path));
                    match entry {
                        Some(e) if e.change == Change::Deleted => return None,
                        // The diff says the file did not exist before, yet it is being followed:
                        // the two sides disagree, so nothing is claimed about its lines.
                        Some(e) if e.change == Change::Added => lines = lines.and(Err(LATER_UNKNOWN)),
                        Some(e) => {
                            path = e.path.clone();
                            lines = match lines {
                                Ok(_) if !e.hunks_known => Err(LATER_UNKNOWN),
                                // Lines a later commit deleted are not in the failing build: dropped.
                                Ok(carried) => carried
                                    .into_iter()
                                    .map(|c| c.through(&e.hunks))
                                    .collect::<Result<Vec<_>, ()>>()
                                    .map(|v| v.into_iter().flatten().collect())
                                    .map_err(|()| LATER_UNKNOWN),
                                unknown => unknown,
                            };
                        }
                        // Not in a cut file list: unchanged or unknown, and nothing says which.
                        None if edge.truncated => lines = lines.and(Err(LATER_UNKNOWN)),
                        None => {}
                    }
                    at = child;
                }
                Some(Touch { path_in_commit: f.path.clone(), path_at_build: path, change: f.change, lines })
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Evidence {
    pub strength: Strength,
    pub frame: usize,
    pub detail: Option<Detail>,
    pub path_match: PathMatch,
    pub distance: u32,
    pub path_in_commit: String,
    pub path_at_build: String,
    pub change: Change,
    /// `(start, lines)` in the commit's own version, and the same lines in the failing build.
    pub hunk: Option<((u32, u32), Span)>,
    pub note: Option<&'static str>,
    /// For `function_overlap`: whether the function's extent or line proximity decided it.
    pub function_basis: Option<FunctionBasis>,
}

impl Evidence {
    fn key(&self, frames: &[Frame]) -> (Strength, usize, Option<Detail>, PathMatch, u32) {
        (self.strength, frames[self.frame].rank, self.detail, self.path_match, self.distance)
    }
}

const OUTSIDE_FUNCTION: &str = "its changed lines are outside the function that contains the frame's line (the extent read from the original source)";

/// The strongest statement one touched file allows about one frame.
fn compare(touch: &Touch, frame: &Frame, frame_index: usize, path_match: PathMatch) -> Evidence {
    let base = Evidence {
        strength: Strength::FileOverlap,
        frame: frame_index,
        detail: None,
        path_match,
        distance: 0,
        path_in_commit: touch.path_in_commit.clone(),
        path_at_build: touch.path_at_build.clone(),
        change: touch.change,
        hunk: None,
        note: None,
        function_basis: None,
    };
    let (carried, line) = match (&touch.lines, frame.line) {
        (Err(why), _) => return Evidence { note: Some(why), ..base },
        (Ok(_), None) => return Evidence { note: Some("the frame has no line number that can be compared with this build"), ..base },
        (Ok(carried), Some(_)) if carried.is_empty() => {
            return Evidence {
                note: Some("none of its changed lines are in the failing build (a rename or mode change, or lines a later commit removed)"),
                ..base
            };
        }
        (Ok(carried), Some(line)) => (carried, line),
    };
    let mut best: Option<Evidence> = None;
    let mut outside_function = false;
    for c in carried {
        let span = c.at_build;
        // Zero inside the span; otherwise the gap to its nearer end.
        let distance = span.start.saturating_sub(line).max(line.saturating_sub(span.end));
        let (strength, basis) = match (distance, frame.function_lines) {
            (0, _) => (Strength::LineOverlap, None),
            (_, Some(f)) if span.start <= f.end && f.start <= span.end => (Strength::FunctionOverlap, Some(FunctionBasis::Extent)),
            (_, Some(_)) => {
                outside_function = true;
                continue;
            }
            (d, None) if d <= PROXIMITY_LINES => (Strength::FunctionOverlap, Some(FunctionBasis::Proximity)),
            _ => continue,
        };
        let detail = if distance == 0 && c.rewritten.iter().any(|r| r.contains(line)) { Detail::Superseded } else { c.detail };
        let candidate = Evidence { strength, detail: Some(detail), distance, hunk: Some((c.hunk, span)), function_basis: basis, ..base.clone() };
        if best.as_ref().is_none_or(|b| (candidate.strength, candidate.detail, candidate.distance) < (b.strength, b.detail, b.distance)) {
            best = Some(candidate);
        }
    }
    best.unwrap_or(if outside_function { Evidence { note: Some(OUTSIDE_FUNCTION), ..base } } else { base })
}

pub struct Scored {
    /// Index into the commit list.
    pub commit: usize,
    /// Strongest first; empty for a commit that touches nothing on the failing path.
    pub evidence: Vec<Evidence>,
    pub files_changed: usize,
}

impl Scored {
    pub fn strength(&self) -> Strength {
        self.evidence.first().map_or(Strength::InRangeOnly, |e| e.strength)
    }
}

/// Scores `suspects` (indexes into `graph`'s commits) against the frames and returns them
/// strongest first. Commits without any overlap keep their listing order at the end.
pub fn rank(graph: &Graph<'_>, suspects: &[usize], frames: &[Frame], path_prefix: &str) -> Vec<Scored> {
    let cleaned: Vec<String> = frames.iter().map(|f| clean_frame_path(&f.file)).collect();
    let mut scored: Vec<Scored> = suspects
        .iter()
        .map(|&n| {
            let touches = graph.touches(n);
            let mut evidence: Vec<Evidence> = Vec::new();
            for (k, frame) in frames.iter().enumerate() {
                // One statement per frame: the strongest any file of the commit allows.
                let best = touches
                    .iter()
                    .filter_map(|t| match_path(&cleaned[k], path_prefix, &t.path_at_build).map(|m| compare(t, frame, k, m)))
                    .min_by_key(|e| e.key(frames));
                evidence.extend(best);
            }
            evidence.sort_by_key(|e| e.key(frames));
            evidence.truncate(MAX_EVIDENCE_PER_COMMIT);
            Scored { commit: n, evidence, files_changed: graph.commits[n].own.files.len() }
        })
        .collect();
    // Stable: equal evidence keeps the listing order, which is newest first.
    scored.sort_by_key(|s| match s.evidence.first() {
        Some(e) => (0, Some(e.key(frames))),
        None => (1, None),
    });
    scored
}

/// The newest commit of the range that changed the frame's file, and the newest one whose
/// changed lines still cover the frame's line. Not a blame: a change older than the range is
/// outside what was uploaded.
pub fn last_changed(scored: &[Scored], frame: usize) -> (Option<usize>, Option<usize>) {
    let newest = |want_line: bool| {
        scored
            .iter()
            .filter(|s| {
                s.evidence.iter().any(|e| e.frame == frame && (!want_line || (e.strength == Strength::LineOverlap && e.detail != Some(Detail::Superseded))))
            })
            .map(|s| s.commit)
            // Commits are listed newest first.
            .min()
    };
    (newest(false), newest(true))
}

/// One piece of evidence as it appears in an answer.
pub fn evidence_json(e: &Evidence, frames: &[Frame]) -> Value {
    let frame = &frames[e.frame];
    let basis = match (e.strength, e.detail) {
        (Strength::LineOverlap, Some(Detail::WholeFileAdded)) => {
            "the commit added this file (or moved it without git detecting a rename), so every line of it counts as changed".to_string()
        }
        (Strength::LineOverlap, Some(Detail::DeletedAdjacent)) => "the commit removed lines exactly at the frame's line".to_string(),
        (Strength::LineOverlap, Some(Detail::Superseded)) => {
            "the commit changed the frame's line, and a later commit in the range changed it again".to_string()
        }
        (Strength::LineOverlap, _) => "the commit's changed lines contain the frame's line".to_string(),
        (Strength::FunctionOverlap, _) if e.function_basis == Some(FunctionBasis::Extent) => match frame.function_lines {
            Some(f) => format!(
                "the commit changed lines inside the function that contains the frame's line ({}lines {}-{} of the original source), {} line(s) from the frame's line",
                frame.function.as_deref().map(|n| format!("`{n}`, ")).unwrap_or_default(),
                f.start,
                f.end,
                e.distance
            ),
            None => "the commit changed lines inside the function that contains the frame's line".to_string(),
        },
        (Strength::FunctionOverlap, _) => format!(
            "line proximity: the commit changed lines {} line(s) from the frame's line; the function's extent is not known (no original source to read it from), so this is proximity within {PROXIMITY_LINES} lines, not a proven change to the same function",
            e.distance
        ),
        (Strength::FileOverlap, _) => match e.note {
            Some(note) => format!("the commit changed this file; {note}"),
            None => format!("the commit changed this file, more than {PROXIMITY_LINES} lines away from the frame's line"),
        },
        (Strength::InRangeOnly, _) => String::new(),
    };
    json!({
        "overlap": e.strength.as_str(),
        "function_basis": e.function_basis.map(FunctionBasis::as_str),
        "detail": e.detail.map(Detail::as_str),
        "frame_ref": frame.reference,
        "frame": { "file": frame.file, "line": frame.line, "function": frame.function, "resolution": frame.resolution,
                   "function_lines": frame.function_lines.map(|f| json!({ "start": f.start, "end": f.end })),
                   "role": if frame.rank == 0 { "failure_site" } else { "caller" }, "stack_position": frame.rank },
        "file": e.path_at_build,
        "path_in_commit": e.path_in_commit,
        "path_match": e.path_match.as_str(),
        "change": e.change.as_str(),
        "hunk": e.hunk.map(|((start, lines), _)| json!({ "start": start, "lines": lines })),
        "hunk_in_failing_build": e.hunk.map(|(_, span)| json!({ "start": span.start, "end": span.end })),
        "distance_lines": e.hunk.map(|_| e.distance),
        "basis": basis,
    })
}

impl<'a> Graph<'a> {
    pub fn commit(&self, n: usize) -> &'a Commit {
        &self.commits[n]
    }

    pub fn position(&self, sha: &str) -> Option<usize> {
        self.index.get(sha).copied()
    }

    /// Whether the failing build's commit is among the uploaded commits at all.
    pub fn has_head(&self) -> bool {
        self.head.is_some()
    }

    /// Commits whose lines cannot be carried to the failing build.
    pub fn unrouted(&self) -> usize {
        (0..self.commits.len()).filter(|&n| self.head != Some(n) && self.route[n].is_none()).count()
    }

    /// `sha` and every ancestor of it among the commits.
    pub fn ancestors_of(&self, sha: &str) -> Vec<bool> {
        let mut inside = vec![false; self.commits.len()];
        let mut stack: Vec<usize> = self.index.get(sha).copied().into_iter().collect();
        while let Some(n) = stack.pop() {
            if std::mem::replace(&mut inside[n], true) {
                continue;
            }
            stack.extend(self.commits[n].parents.iter().filter_map(|p| self.index.get(p.as_str()).copied()));
        }
        inside
    }
}

#[cfg(test)]
mod tests;
