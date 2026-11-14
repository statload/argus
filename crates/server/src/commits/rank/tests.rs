use super::*;

fn sha(name: &str) -> String {
    format!("{name:0<40}")
}

fn file(path: &str, hunks: &[[u32; 4]]) -> FileChange {
    FileChange {
        path: path.into(),
        old_path: None,
        change: Change::Modified,
        hunks: hunks.iter().map(|h| Hunk { new_start: h[0], new_count: h[1], old: Some((h[2], h[3])) }).collect(),
        hunks_known: true,
    }
}

fn commit(name: &str, parents: &[&str], files: Vec<FileChange>) -> Commit {
    Commit {
        sha: sha(name),
        parents: parents.iter().map(|p| sha(p)).collect(),
        own: Diff { files, truncated: false },
        parent_diffs: Vec::new(),
        diff_unavailable: false,
    }
}

fn frame(file: &str, line: u32, rank: usize) -> Frame {
    Frame { reference: format!("frame:e1:0.{rank}"), file: file.into(), line: Some(line), function: None, resolution: "resolved", rank, function_lines: None }
}

/// Ranks every commit of `commits` (newest first; the first is the failing build's commit).
fn ranked(commits: &[Commit], frames: &[Frame], prefix: &str) -> Vec<(String, &'static str, Option<&'static str>)> {
    let graph = Graph::new(commits, &commits[0].sha);
    let all: Vec<usize> = (0..commits.len()).collect();
    rank(&graph, &all, frames, prefix)
        .iter()
        .map(|s| {
            let name = commits[s.commit].sha.trim_end_matches('0').to_string();
            (name, s.strength().as_str(), s.evidence.first().and_then(|e| e.detail).map(Detail::as_str))
        })
        .collect()
}

#[test]
fn a_commit_that_changed_the_failing_line_outranks_one_that_changed_the_file_and_one_that_did_neither() {
    // History, oldest first: `far` changes line 200 of offer.ts, `docs` a README, `hit` lines 14-18.
    let commits = [
        commit("c3", &["c2"], vec![file("src/offer.ts", &[[14, 5, 14, 3]])]),
        commit("c2", &["c1"], vec![file("README.md", &[[1, 1, 1, 1]])]),
        commit("c1", &["c0"], vec![file("src/offer.ts", &[[200, 1, 200, 1]])]),
    ];
    let frames = [frame("src/offer.ts", 16, 0), frame("src/app.ts", 4, 1)];
    assert_eq!(
        ranked(&commits, &frames, ""),
        [("c3".to_string(), "line_overlap", Some("changed_lines")), ("c1".to_string(), "file_overlap", None), ("c2".to_string(), "in_range_only", None)]
    );
}

#[test]
fn lines_are_carried_to_the_failing_build_through_later_commits() {
    // `old` rewrote lines 40-42. Afterwards `shift` inserted 30 lines at the top of the file,
    // so in the failing build those lines are 70-72 — and the frame says 71.
    let commits =
        [commit("shift", &["old"], vec![file("src/pay.ts", &[[1, 30, 0, 0]])]), commit("old", &["root"], vec![file("src/pay.ts", &[[40, 3, 40, 3]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let scored = rank(&graph, &[0, 1], &[frame("src/pay.ts", 71, 0)], "");
    assert_eq!((scored[0].commit, scored[0].strength()), (1, Strength::LineOverlap));
    let e = &scored[0].evidence[0];
    assert_eq!(e.hunk, Some(((40, 3), Span { start: 70, end: 72 })));
    // The commit that only moved the lines changed lines 1-30: forty lines away is the same file, no more.
    assert_eq!((scored[1].commit, scored[1].strength()), (0, Strength::FileOverlap));

    // Compared without carrying, line 41 of the failing build would wrongly point at `old`,
    // whose own numbers are 40-42. Carried, those lines are 29 lines further down.
    let scored = rank(&graph, &[0, 1], &[frame("src/pay.ts", 41, 0)], "");
    assert_eq!((scored[0].commit, scored[0].strength()), (0, Strength::FunctionOverlap));
    assert_eq!((scored[1].commit, scored[1].strength()), (1, Strength::FileOverlap));
}

#[test]
fn nearby_changes_are_function_overlap_by_proximity_and_only_within_the_window() {
    let at = |start: u32| commit("c", &["p"], vec![file("src/a.ts", &[[start, 1, start, 1]])]);
    let strength = |start: u32| {
        let commits = [at(start)];
        let graph = Graph::new(&commits, &commits[0].sha);
        let s = rank(&graph, &[0], &[frame("src/a.ts", 100, 0)], "");
        (s[0].strength(), s[0].evidence.first().map(|e| e.distance))
    };
    assert_eq!(strength(100), (Strength::LineOverlap, Some(0)));
    assert_eq!(strength(99), (Strength::FunctionOverlap, Some(1)));
    assert_eq!(strength(100 + PROXIMITY_LINES), (Strength::FunctionOverlap, Some(PROXIMITY_LINES)));
    assert_eq!(strength(101 + PROXIMITY_LINES).0, Strength::FileOverlap);
    assert_eq!(strength(99 - PROXIMITY_LINES).0, Strength::FileOverlap);
}

#[test]
fn a_known_function_extent_replaces_line_proximity() {
    // The failing line 100 is inside a function that spans lines 60-140 of the failing build.
    let in_function = |start: u32| {
        let commits = [commit("c", &["p"], vec![file("src/a.ts", &[[start, 1, start, 1]])])];
        let graph = Graph::new(&commits, &commits[0].sha);
        let mut f = frame("src/a.ts", 100, 0);
        f.function_lines = Some(Span { start: 60, end: 140 });
        f.function = Some("render".into());
        let s = rank(&graph, &[0], &[f.clone()], "");
        let e = s[0].evidence.first().cloned();
        (s[0].strength(), e.as_ref().and_then(|e| e.function_basis), e.map(|e| evidence_json(&e, &[f])))
    };
    // Far from the line but inside the function: the same function, by its extent.
    let (strength, basis, json) = in_function(62);
    assert_eq!((strength, basis), (Strength::FunctionOverlap, Some(FunctionBasis::Extent)));
    let json = json.unwrap();
    assert_eq!(json["function_basis"], "function_extent");
    assert!(json["basis"].as_str().unwrap().contains("inside the function that contains the frame's line (`render`, lines 60-140"), "{json}");
    assert_eq!(json["frame"]["function_lines"], serde_json::json!({ "start": 60, "end": 140 }));
    // Close to the line but in the next function: not the same function, however close.
    let (strength, basis, json) = in_function(141);
    assert_eq!((strength, basis), (Strength::FileOverlap, None));
    assert!(json.unwrap()["basis"].as_str().unwrap().contains("outside the function that contains the frame's line"));
    // The failing line itself is still a line overlap.
    assert_eq!(in_function(100).0, Strength::LineOverlap);

    // Without an extent: proximity, labelled as such.
    let commits = [commit("c", &["p"], vec![file("src/a.ts", &[[95, 1, 95, 1]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let s = rank(&graph, &[0], &[frame("src/a.ts", 100, 0)], "");
    let e = &s[0].evidence[0];
    assert_eq!((e.strength, e.function_basis), (Strength::FunctionOverlap, Some(FunctionBasis::Proximity)));
    let json = evidence_json(e, &[frame("src/a.ts", 100, 0)]);
    assert_eq!(json["function_basis"], "line_proximity");
    assert!(json["basis"].as_str().unwrap().starts_with("line proximity:"), "{json}");
}

#[test]
fn the_failure_site_weighs_more_than_a_caller_within_the_same_strength() {
    let commits = [
        commit("caller", &["site"], vec![file("src/app.ts", &[[4, 1, 4, 1]])]),
        commit("site", &["near"], vec![file("src/offer.ts", &[[16, 1, 16, 1]])]),
        commit("near", &["root"], vec![file("src/offer.ts", &[[20, 1, 20, 1]])]),
    ];
    let frames = [frame("src/offer.ts", 16, 0), frame("src/app.ts", 4, 1)];
    let order = ranked(&commits, &frames, "");
    // Both `site` and `caller` changed a frame's exact line; the top frame's commit comes first
    // although the other one is newer. A nearby change to the failure site is still weaker than
    // an exact hit on a caller: strength first, then position in the stack.
    assert_eq!(
        order.iter().map(|o| (o.0.as_str(), o.1)).collect::<Vec<_>>(),
        [("site", "line_overlap"), ("caller", "line_overlap"), ("near", "function_overlap")]
    );
}

#[test]
fn a_rename_between_the_commit_and_the_failing_build_is_followed() {
    let mut moved = file("src/billing/charge.ts", &[]);
    moved.old_path = Some("src/pay.ts".into());
    moved.change = Change::Renamed;
    let commits = [commit("move", &["edit"], vec![moved]), commit("edit", &["root"], vec![file("src/pay.ts", &[[7, 2, 7, 2]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let scored = rank(&graph, &[0, 1], &[frame("src/billing/charge.ts", 8, 0)], "");
    let e = &scored[0].evidence[0];
    assert_eq!(
        (scored[0].commit, e.strength, e.path_in_commit.as_str(), e.path_at_build.as_str()),
        (1, Strength::LineOverlap, "src/pay.ts", "src/billing/charge.ts")
    );
    // The rename itself changed no line: it touched the file, nothing more.
    assert_eq!((scored[1].commit, scored[1].strength()), (0, Strength::FileOverlap));
    // The old name is not a file of the failing build.
    assert!(rank(&graph, &[0, 1], &[frame("src/pay.ts", 8, 0)], "").iter().all(|s| s.strength() == Strength::InRangeOnly));
}

#[test]
fn a_file_deleted_later_or_by_the_commit_is_not_on_the_failing_path() {
    let mut gone = file("src/old.ts", &[]);
    gone.change = Change::Deleted;
    let commits = [commit("delete", &["edit"], vec![gone]), commit("edit", &["root"], vec![file("src/old.ts", &[[3, 1, 3, 1]])])];
    assert!(ranked(&commits, &[frame("src/old.ts", 3, 0)], "").iter().all(|r| r.1 == "in_range_only"));
}

#[test]
fn deletions_added_files_and_rewritten_lines_are_labelled() {
    // A removed guard: two lines deleted after line 15, so the deletion sits between 15 and 16.
    let deletion = [commit("guard", &["p"], vec![file("src/a.ts", &[[15, 0, 16, 2]])])];
    assert_eq!(ranked(&deletion, &[frame("src/a.ts", 16, 0)], "")[0], ("guard".to_string(), "line_overlap", Some("deleted_lines_adjacent")));

    let mut added = file("src/new.ts", &[[1, 80, 0, 0]]);
    added.change = Change::Added;
    let commits = [commit("precise", &["new"], vec![file("src/new.ts", &[[40, 1, 40, 1]])]), commit("new", &["p"], vec![added])];
    // The newer commit rewrote line 40 of the file the older one added: both overlap the line;
    // the precise change comes first, the earlier one is marked as changed again since.
    assert_eq!(
        ranked(&commits, &[frame("src/new.ts", 40, 0)], ""),
        [("precise".to_string(), "line_overlap", Some("changed_lines")), ("new".to_string(), "line_overlap", Some("changed_then_changed_again"))]
    );
    assert_eq!(ranked(&commits, &[frame("src/new.ts", 70, 0)], "")[0], ("new".to_string(), "line_overlap", Some("whole_file_added")));
}

#[test]
fn lines_a_later_commit_removed_are_not_in_the_failing_build() {
    // `wrote` changed lines 10-20. `trim` then deleted old lines 8-12 (five lines, after new line 7):
    // what is left of the change is old 13-20, now lines 8-15.
    let trim = commit("trim", &["wrote"], vec![file("src/a.ts", &[[7, 0, 8, 5]])]);
    let commits = [trim, commit("wrote", &["root"], vec![file("src/a.ts", &[[10, 11, 10, 11]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let span = |line: u32| {
        let s = rank(&graph, &[1], &[frame("src/a.ts", line, 0)], "");
        (s[0].strength(), s[0].evidence.first().and_then(|e| e.hunk).map(|(_, at)| (at.start, at.end)))
    };
    assert_eq!(span(8), (Strength::LineOverlap, Some((8, 15))));
    assert_eq!(span(15), (Strength::LineOverlap, Some((8, 15))));
    // Line 7 is the untouched line before the gap: near the change, not part of it.
    assert_eq!(span(7), (Strength::FunctionOverlap, Some((8, 15))));

    // `gone` deleted everything the earlier commit had changed: that commit changed the file,
    // and none of its lines are there to overlap anything.
    let gone = commit("gone", &["wrote"], vec![file("src/a.ts", &[[5, 0, 6, 20]])]);
    let commits = [gone, commit("wrote", &["root"], vec![file("src/a.ts", &[[10, 11, 10, 11]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let s = rank(&graph, &[0, 1], &[frame("src/a.ts", 6, 0)], "");
    assert_eq!((s[0].commit, s[0].strength(), s[0].evidence[0].detail), (0, Strength::LineOverlap, Some(Detail::DeletedAdjacent)));
    assert_eq!((s[1].commit, s[1].strength()), (1, Strength::FileOverlap));
    assert!(s[1].evidence[0].note.unwrap().contains("none of its changed lines are in the failing build"));
}

#[test]
fn without_line_ranges_or_a_route_only_the_file_can_be_claimed() {
    // A binary / cut hunk list.
    let mut cut = file("src/a.ts", &[]);
    cut.hunks_known = false;
    let commits = [commit("cut", &["p"], vec![cut])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let s = rank(&graph, &[0], &[frame("src/a.ts", 5, 0)], "");
    assert_eq!((s[0].strength(), s[0].evidence[0].note), (Strength::FileOverlap, Some(HUNKS_UNKNOWN)));

    // The diff of the commit in between was not sent (edge of a shallow clone).
    let mut blind = commit("blind", &["old"], vec![]);
    blind.diff_unavailable = true;
    let commits =
        [commit("head", &["blind"], vec![file("README.md", &[[1, 1, 1, 1]])]), blind, commit("old", &["root"], vec![file("src/a.ts", &[[5, 1, 5, 1]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    assert_eq!(graph.unrouted(), 1);
    let s = rank(&graph, &[0, 1, 2], &[frame("src/a.ts", 5, 0)], "");
    assert_eq!((s[0].commit, s[0].strength(), s[0].evidence[0].note), (2, Strength::FileOverlap, Some(NO_ROUTE)));

    // A later commit changed the file beyond the build's file limit: lines unknown from there on.
    let mut later = commit("later", &["old"], vec![file("other.ts", &[[1, 1, 1, 1]])]);
    later.own.truncated = true;
    let commits = [later, commit("old", &["root"], vec![file("src/a.ts", &[[5, 1, 5, 1]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let s = rank(&graph, &[0, 1], &[frame("src/a.ts", 5, 0)], "");
    assert_eq!((s[0].commit, s[0].strength(), s[0].evidence[0].note), (1, Strength::FileOverlap, Some(LATER_UNKNOWN)));

    // A frame without a line (a sample from another build) is compared per file.
    let commits = [commit("c", &["p"], vec![file("src/a.ts", &[[5, 1, 5, 1]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let mut f = frame("src/a.ts", 5, 0);
    f.line = None;
    assert_eq!(rank(&graph, &[0], &[f], "")[0].strength(), Strength::FileOverlap);
}

#[test]
fn a_merge_carries_lines_through_the_diff_against_each_parent() {
    // main:    root ── m1 ──────── merge (head)
    // feature:    └── f1 ──────────┘
    // f1 changed line 10 of a.ts. m1 added 5 lines at the top of the same file on main, so after
    // the merge f1's line is 15. The merge resolved a conflict on line 30 itself.
    let mut merge = commit(
        "merge",
        &["m1", "f1"],
        vec![FileChange {
            path: "src/a.ts".into(),
            old_path: None,
            change: Change::Modified,
            hunks: vec![Hunk { new_start: 30, new_count: 1, old: None }],
            hunks_known: true,
        }],
    );
    merge.parent_diffs = vec![
        (sha("m1"), Diff { files: vec![file("src/a.ts", &[[15, 1, 15, 1], [30, 1, 30, 1]])], truncated: false }),
        (sha("f1"), Diff { files: vec![file("src/a.ts", &[[1, 5, 0, 0], [30, 1, 25, 1]])], truncated: false }),
    ];
    let commits =
        [merge.clone(), commit("m1", &["root"], vec![file("src/a.ts", &[[1, 5, 0, 0]])]), commit("f1", &["root"], vec![file("src/a.ts", &[[10, 1, 10, 1]])])];
    let top = |line: u32| {
        let graph = Graph::new(&commits, &commits[0].sha);
        let s = rank(&graph, &[0, 1, 2], &[frame("src/a.ts", line, 0)], "");
        (commits[s[0].commit].sha.trim_end_matches('0').to_string(), s[0].strength())
    };
    assert_eq!(top(15), ("f1".to_string(), Strength::LineOverlap));
    assert_eq!(top(3), ("m1".to_string(), Strength::LineOverlap));
    assert_eq!(top(30), ("merge".to_string(), Strength::LineOverlap));

    // Without the diff against the feature parent, f1's lines cannot be placed in the failing build.
    merge.parent_diffs.pop();
    let commits = [merge, commits[1].clone(), commits[2].clone()];
    let graph = Graph::new(&commits, &commits[0].sha);
    let s = rank(&graph, &[0, 1, 2], &[frame("src/a.ts", 15, 0)], "");
    let f1 = s.iter().find(|x| x.commit == 2).unwrap();
    assert_eq!((f1.strength(), f1.evidence[0].note), (Strength::FileOverlap, Some(NO_ROUTE)));
}

#[test]
fn frame_paths_meet_repository_paths_through_the_build_path_prefix() {
    assert_eq!(match_path("src/offer.ts", "apps/web", "apps/web/src/offer.ts"), Some(PathMatch::Prefix));
    assert_eq!(match_path("src/offer.ts", "", "src/offer.ts"), Some(PathMatch::Prefix));
    // A file hoisted out of the app directory (`../../packages/ui/x.ts` loses its `..` at symbolication).
    assert_eq!(match_path("packages/ui/x.ts", "apps/web", "packages/ui/x.ts"), Some(PathMatch::Exact));
    // An absolute runtime path, or a missing prefix: only a suffix ties them, and it is labelled.
    assert_eq!(match_path("/srv/app/src/offer.ts", "", "src/offer.ts"), Some(PathMatch::Suffix));
    assert_eq!(match_path("src/offer.ts", "", "apps/web/src/offer.ts"), Some(PathMatch::Suffix));
    assert_eq!(match_path("src/offer.ts", "apps/web", "apps/api/src/offer.ts"), Some(PathMatch::Suffix));
    // A bare file name is not enough to tie two paths together.
    assert_eq!(match_path("index.ts", "", "packages/a/index.ts"), None);
    assert_eq!(match_path("src/offer.ts", "apps/web", "apps/web/src/offer.tsx"), None);
    assert_eq!(match_path("src/my-offer.ts", "", "offer.ts"), None);

    assert_eq!(clean_frame_path("app:///src/a.ts"), "src/a.ts");
    assert_eq!(clean_frame_path("webpack:///./src/a.ts"), "src/a.ts");
    assert_eq!(clean_frame_path("./src/../lib/a.ts"), "lib/a.ts");
    assert_eq!(clean_frame_path("/srv/app/a.ts"), "/srv/app/a.ts");

    // With the prefix, a monorepo commit matches exactly and outranks a suffix match elsewhere.
    let commits = [
        commit("api", &["web"], vec![file("apps/api/src/offer.ts", &[[16, 1, 16, 1]])]),
        commit("web", &["p"], vec![file("apps/web/src/offer.ts", &[[16, 1, 16, 1]])]),
    ];
    let order = ranked(&commits, &[frame("src/offer.ts", 16, 0)], "apps/web");
    assert_eq!(order.iter().map(|o| o.0.as_str()).collect::<Vec<_>>(), ["web", "api"]);
}

#[test]
fn the_newest_change_to_a_file_and_to_a_line_are_reported_separately() {
    let commits = [
        commit("c3", &["c2"], vec![file("src/a.ts", &[[90, 1, 90, 1]])]),
        commit("c2", &["c1"], vec![file("src/a.ts", &[[10, 1, 10, 1]])]),
        commit("c1", &["root"], vec![file("src/a.ts", &[[10, 1, 10, 1]])]),
    ];
    let graph = Graph::new(&commits, &commits[0].sha);
    let scored = rank(&graph, &[0, 1, 2], &[frame("src/a.ts", 10, 0), frame("src/b.ts", 1, 1)], "");
    // c3 is the newest change to the file; c2 the newest to the line (c1's change was rewritten by c2).
    assert_eq!(last_changed(&scored, 0), (Some(0), Some(1)));
    assert_eq!(last_changed(&scored, 1), (None, None));
}

#[test]
fn evidence_names_the_frame_the_hunk_and_the_kind_of_overlap() {
    let commits = [commit("c1", &["root"], vec![file("src/offer.ts", &[[14, 5, 14, 3]])])];
    let graph = Graph::new(&commits, &commits[0].sha);
    let mut f = frame("src/offer.ts", 16, 0);
    f.function = Some("validateOffer".into());
    let frames = [f];
    let scored = rank(&graph, &[0], &frames, "");
    let e = evidence_json(&scored[0].evidence[0], &frames);
    assert_eq!(
        (e["overlap"].as_str(), e["frame_ref"].as_str(), e["frame"]["role"].as_str(), e["frame"]["function"].as_str()),
        (Some("line_overlap"), Some("frame:e1:0.0"), Some("failure_site"), Some("validateOffer"))
    );
    assert_eq!(
        (e["hunk"].clone(), e["hunk_in_failing_build"].clone(), e["distance_lines"].as_u64()),
        (json!({ "start": 14, "lines": 5 }), json!({ "start": 14, "end": 18 }), Some(0))
    );
    assert!(e["basis"].as_str().unwrap().contains("changed lines contain the frame's line"));
    // No field is a number pretending to be a probability.
    assert!(e.as_object().unwrap().keys().all(|k| !k.contains("confidence") && !k.contains("score") && !k.contains("probability")));
}
