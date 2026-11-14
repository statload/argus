//! Markdown rendering of a handoff document, for agents and people who read prose better than
//! JSON. Same content, nothing added. Captured text never becomes markup: multi-line values go
//! into fenced blocks whose fence is longer than any backtick run inside, single values into
//! inline code with backticks and line breaks removed — so an exception message cannot close
//! its block and continue as a heading or an instruction-looking paragraph.

use serde_json::Value;
use std::fmt::Write;

fn fenced(out: &mut String, text: &str) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let _ = writeln!(out, "{fence}untrusted\n{}\n{fence}", text.trim_end_matches('\n'));
}

/// One captured value on one line.
fn inline(v: &Value) -> String {
    let text = match v {
        Value::Null => return "—".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let clean: String = text
        .chars()
        .map(|c| {
            if c == '`' {
                '\''
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .take(300)
        .collect();
    format!("`{clean}`")
}

fn plain(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn bullets(out: &mut String, items: &Value) {
    for item in items.as_array().into_iter().flatten() {
        let _ = writeln!(out, "- {}", plain(item));
    }
}

fn location(l: &Value) -> String {
    let line = l["line"].as_u64().map(|n| format!(":{n}")).unwrap_or_default();
    format!("{}{line} in {}", inline(&l["file"]), inline(&l["function"]))
}

fn counted(v: &Value) -> String {
    let bound = if v["bound"] == "exact" { "exact" } else { "at least (lower bound)" };
    format!("{} — {bound}", plain(&v["value"]))
}

pub(crate) fn render(doc: &Value) -> String {
    let mut o = String::new();
    let issue = &doc["issue"];
    let _ = writeln!(o, "# Argus handoff: issue #{}\n", plain(&issue["short_id"]));
    let _ = writeln!(
        o,
        "Schema `{}` v{} · generated {} · project {} · issue id `{}` · digest `{}`\n",
        plain(&doc["schema"]),
        plain(&doc["schema_version"]),
        plain(&doc["generated_at"]),
        inline(&doc["project"]["slug"]),
        plain(&issue["id"]),
        plain(&doc["digest"])
    );
    let _ = writeln!(
        o,
        "> **Untrusted content.** {}\n> In this rendering such text appears only inside `untrusted` fenced blocks and inline code.\n",
        plain(&doc["untrusted"]["notice"])
    );

    let _ = writeln!(o, "## Strength of this handoff: {}\n", plain(&doc["strength"]["level"]).to_uppercase());
    bullets(&mut o, &doc["strength"]["reasons"]);
    let completeness = &doc["coverage"]["completeness"];
    if completeness.is_object() {
        let _ = writeln!(
            o,
            "\nCoverage of the investigation: {} — how much of what happened was observed (`coverage.completeness`).\n",
            plain(&completeness["score"]["level"]).to_uppercase()
        );
        // The same block every other surface carries (docs/adr/0029), in one rendering.
        let _ = write!(o, "{}", crate::coverage::model::limits_markdown(&completeness["limits"], plain));
    }

    let _ = writeln!(o, "\n## Issue\n");
    let _ = writeln!(
        o,
        "- State: {} · level: {} · platform: {} · occurrences: {}",
        plain(&issue["state"]),
        inline(&issue["level"]),
        inline(&issue["platform"]),
        plain(&issue["occurrence_count"])
    );
    let _ = writeln!(
        o,
        "- First seen {} (release {}) · last seen {} (release {})",
        plain(&issue["first_seen_at"]),
        inline(&issue["first_release"]),
        plain(&issue["last_seen_at"]),
        inline(&issue["last_release"])
    );
    let _ = writeln!(o, "- Title: {}", inline(&issue["title"]));
    let _ = writeln!(o, "- Culprit: {}", inline(&issue["culprit"]));

    let test = &doc["test_expectations"];
    let actual = &test["actual"];
    let _ = writeln!(o, "\n## Failure\n");
    let _ = writeln!(
        o,
        "- Exception type: {} · handled: {} · evidence: {}",
        inline(&actual["exception_type"]),
        plain(&actual["handled"]),
        plain(&actual["evidence_ref"])
    );
    if actual["at"].is_object() {
        let _ = writeln!(o, "- Raised at: {} ({})", location(&actual["at"]), plain(&actual["at"]["resolution"]));
    } else {
        let _ = writeln!(o, "- Raised at: unknown (no usable source location)");
    }
    if let Some(message) = actual["message"].as_str() {
        let _ = writeln!(o, "\nMessage:\n");
        fenced(&mut o, message);
    }

    let code = &doc["code"];
    let _ = writeln!(o, "\n## Code to look at\n");
    let locations = code["locations"].as_array().map(Vec::as_slice).unwrap_or_default();
    if locations.is_empty() {
        let _ = writeln!(o, "No in-app code location is known.");
    }
    for (n, l) in locations.iter().enumerate() {
        let hint = l["repo_path_hint"].as_str().map(|h| format!(" · repository path (guess): {}", inline(&Value::String(h.to_string())))).unwrap_or_default();
        let _ = writeln!(o, "{}. {} — {} · {} · {}{hint}", n + 1, location(l), plain(&l["role"]), plain(&l["resolution"]), plain(&l["evidence_ref"]));
    }
    let scope = &code["suspected_scope"];
    let files: Vec<String> = scope["files"].as_array().into_iter().flatten().map(inline).collect();
    let _ = writeln!(o, "\nSuspected scope: {}", if files.is_empty() { "none (no usable location)".to_string() } else { files.join(", ") });
    let _ = writeln!(o, "\n{}", plain(&scope["basis"]));
    let _ = writeln!(o, "\nFailing build's commit: {}", inline(&code["repository"]["git_sha"]));

    let sc = &code["suspect_commits"];
    let _ = writeln!(o, "\n## Suspect commits — {}\n", plain(&sc["label"]));
    let _ = writeln!(
        o,
        "Status: {} · release {} ({}) · baseline {} · range complete: {}\n",
        plain(&sc["status"]),
        inline(&sc["release"]["target"]),
        plain(&sc["release"]["basis"]),
        inline(&sc["release"]["baseline"]),
        plain(&sc["range"]["complete"])
    );
    let _ = writeln!(o, "Summary: {}\n", inline(&sc["summary"]));
    for s in sc["suspects"].as_array().into_iter().flatten() {
        let author = if s["author"]["name"].is_string() { format!(" · by {}", inline(&s["author"]["name"])) } else { String::new() };
        let _ = writeln!(
            o,
            "{}. `{}` {} — **{}**{author} · {}",
            plain(&s["rank"]),
            plain(&s["short_sha"]),
            inline(&s["subject"]),
            plain(&s["strength"]),
            plain(&s["ref"])
        );
        for e in s["evidence"].as_array().into_iter().flatten() {
            let hunk = match (e["hunk_in_failing_build"]["start"].as_u64(), e["hunk_in_failing_build"]["end"].as_u64()) {
                (Some(a), Some(b)) => format!(" · changed lines {a}–{b} of the failing build"),
                _ => String::new(),
            };
            let _ = writeln!(
                o,
                "   - {}: {} ({}) · {}{hunk} — {}",
                plain(&e["overlap"]),
                location(&e["frame"]),
                plain(&e["frame"]["role"]),
                plain(&e["frame_ref"]),
                plain(&e["basis"])
            );
        }
    }
    let others = sc["counts"]["no_overlap"].as_u64().unwrap_or(0);
    if others > 0 {
        let _ = writeln!(o, "\n{others} commit(s) in the range touch no file on the failing path (not suspects).");
    }
    for w in sc["warnings"].as_array().into_iter().flatten() {
        let _ = writeln!(o, "- {}", inline(w));
    }
    let owners = &code["owners"];
    let _ = writeln!(o, "\nOwners (CODEOWNERS of the failing build, {}; status: {}):\n", inline(&owners["source"]), plain(&owners["status"]));
    for f in owners["files"].as_array().into_iter().flatten() {
        let names: Vec<String> = f["owners"].as_array().into_iter().flatten().map(inline).collect();
        let last = &f["last_changed_in_range"]["file"];
        let changed = if last.is_object() { format!(" · last changed in the known range by commit `{}`", plain(&last["short_sha"])) } else { String::new() };
        let _ = writeln!(o, "- {} — {}{changed}", inline(&f["file"]), if names.is_empty() { "no owner known".to_string() } else { names.join(", ") });
    }

    for s in doc["evidence"]["samples"].as_array().into_iter().flatten() {
        let _ = writeln!(
            o,
            "\n## Stack of event `{}`\n\nRelease {} · environment {} · platform {} · symbolication: {}\n",
            plain(&s["event_id"]),
            inline(&s["release"]),
            inline(&s["environment"]),
            inline(&s["platform"]),
            plain(&s["symbolication_status"])
        );
        let mut text = String::new();
        for exc in s["exceptions"].as_array().into_iter().flatten() {
            let _ = writeln!(text, "{}: {}", plain(&exc["type"]), plain(&exc["message"]));
            for f in exc["frames"].as_array().into_iter().flatten() {
                let pos = match (f["line"].as_u64(), f["column"].as_u64()) {
                    (Some(l), Some(c)) => format!(":{l}:{c}"),
                    (Some(l), None) => format!(":{l}"),
                    _ => String::new(),
                };
                let _ = writeln!(
                    text,
                    "  at {} ({}{pos}) [{}{}]",
                    f["function"].as_str().unwrap_or("?"),
                    f["file"].as_str().unwrap_or("?"),
                    if f["in_app"] == true { "in-app, " } else { "" },
                    plain(&f["resolution"])
                );
                if let Some(line) = f["context"]["line"].as_str() {
                    for pre in f["context"]["pre"].as_array().into_iter().flatten() {
                        let _ = writeln!(text, "      | {}", plain(pre));
                    }
                    let _ = writeln!(text, "    > | {line}");
                    for post in f["context"]["post"].as_array().into_iter().flatten() {
                        let _ = writeln!(text, "      | {}", plain(post));
                    }
                }
            }
            if exc["frames_omitted"].as_u64().unwrap_or(0) > 0 {
                let _ = writeln!(text, "  … {} more frame(s) in the event", plain(&exc["frames_omitted"]));
            }
        }
        fenced(&mut o, &text);
    }

    let timeline = doc["evidence"]["timeline"].as_array().map(Vec::as_slice).unwrap_or_default();
    let _ = writeln!(o, "\n## What happened before (same session, oldest first)\n");
    if timeline.is_empty() {
        let _ = writeln!(o, "No session timeline is available for the sample event.");
    } else {
        let mut text = String::new();
        for e in timeline {
            let extra: Vec<String> = [("outcome", &e["outcome"]), ("error_code", &e["error_code"]), ("exception", &e["exception"]["type"])]
                .iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| format!("{k}={}", plain(v)))
                .collect();
            let _ = writeln!(text, "{}  {:<10} {} {}", plain(&e["occurred_at"]), plain(&e["kind"]), plain(&e["name"]), extra.join(" "));
        }
        fenced(&mut o, &text);
    }

    let releases = &doc["evidence"]["releases"];
    let _ = writeln!(o, "\n## Releases\n");
    let _ = writeln!(
        o,
        "- First observed in: {} · last release seen before it: {} · last seen in: {}",
        inline(&releases["first_observed_in"]),
        inline(&releases["last_release_seen_before"]),
        inline(&releases["last_seen_in"])
    );
    for v in releases["verdicts"].as_array().into_iter().flatten() {
        let _ = writeln!(
            o,
            "- Verdict {} in release {} ({} / {})",
            inline(&v["verdict"]),
            inline(&v["release"]),
            inline(&v["environment"]),
            inline(&v["platform"])
        );
    }
    let _ = writeln!(o, "\n{}", plain(&releases["note"]));

    let causal = &doc["evidence"]["causal"];
    if causal.is_object() {
        let _ = writeln!(o, "\n## Cause and effect — {}\n", plain(&causal["status"]));
        let who = |e: &Value| {
            let issue =
                if e["issue"].is_object() { format!(" · issue #{} {}", plain(&e["issue"]["short_id"]), inline(&e["issue"]["title"])) } else { String::new() };
            format!("{} ({}, {}){issue}", inline(&e["label"]), plain(&e["type"]), plain(&e["platform"]))
        };
        for r in causal["root_candidates"].as_array().into_iter().flatten() {
            if r["is_this_failure"] == true {
                let _ = writeln!(o, "- Root candidate: this failure itself. {}", plain(&r["why_the_chain_ends_here"]));
            } else {
                let _ = writeln!(o, "- Root candidate [{}]: {} · {}", plain(&r["strength"]), who(r), plain(&r["evidence_ref"]));
                let _ = writeln!(o, "  - Above it: {}", plain(&r["why_the_chain_ends_here"]));
            }
        }
        for c in causal["consequences"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- Consequence [{}]: {} · {}", plain(&c["strength"]), who(c), plain(&c["evidence_ref"]));
        }
        for u in causal["also_happened_unproven"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- Also happened, no proven link [{}]: {}", plain(&u["relation"]), who(u));
        }
        for g in causal["gaps"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- Gap: {}", inline(g));
        }
        let _ = writeln!(o, "\n{}", plain(&causal["note"]));
    }

    let deps = &doc["evidence"]["dependencies"];
    if deps.is_object() && (deps["on_causal_path"].as_array().is_some_and(|a| !a.is_empty()) || deps["in_same_trace"].as_array().is_some_and(|a| !a.is_empty()))
    {
        let _ = writeln!(o, "\n## Dependency calls — {}\n", plain(&deps["status"]));
        let line = |e: &Value| {
            let baseline = if e["baseline"].is_object() {
                format!(
                    " · baseline p50 {} ms / p95 {} ms over {} calls",
                    plain(&e["baseline"]["p50_ms"]),
                    plain(&e["baseline"]["p95_ms"]),
                    plain(&e["baseline"]["calls"])
                )
            } else {
                " · no baseline".to_string()
            };
            format!("{} · observed p50 {} ms{baseline} · {}", inline(&e["statement"]), plain(&e["duration_ms"]["p50"]), plain(&e["ref"]))
        };
        for e in deps["on_causal_path"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- On the causal path: {}", line(e));
        }
        for e in deps["in_same_trace"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- Same trace only: {}", line(e));
        }
        for a in deps["queue"]["attempts"].as_array().into_iter().flatten() {
            let _ = writeln!(
                o,
                "- Queue {}: {} occurrence(s) — {} on a retry attempt, {} on the final attempt",
                inline(&a["queue_namespace"]),
                plain(&a["occurrences"]),
                plain(&a["retry_attempts"]),
                plain(&a["exhausted"])
            );
        }
        let _ = writeln!(o, "\n{}", plain(&deps["note"]));
    }

    let flows = &doc["evidence"]["flow_impact"];
    if flows.is_object() && flows["status"] != "not_available" {
        let _ = writeln!(o, "\n## Business flows — {}\n", plain(&flows["status"]));
        let percent = |v: &Value| v.as_f64().map_or_else(|| "—".to_string(), |r| format!("{:.1} %", r * 100.0));
        for f in flows["flows"].as_array().into_iter().flatten() {
            let critical = if f["critical"] == true { ", critical" } else { "" };
            let _ = writeln!(o, "- Flow {}{critical}: {} linked run(s), outcomes {}", inline(&f["flow"]), plain(&f["runs"]), plain(&f["outcomes"]));
        }
        for b in flows["before_after"].as_array().into_iter().flatten() {
            let (before, after) = (&b["before"], &b["after"]);
            let _ = writeln!(
                o,
                "- {} before → after the issue appeared: completion {} → {}, failure {} → {}, abandonment {} → {}; worse: {}",
                inline(&b["flow"]),
                percent(&before["completion"]),
                percent(&after["completion"]),
                percent(&before["failure"]),
                percent(&after["failure"]),
                percent(&before["abandonment"]),
                percent(&after["abandonment"]),
                plain(&b["worse"])
            );
        }
        for s in flows["signals"].as_array().into_iter().flatten() {
            let _ = writeln!(o, "- Signal {} on {}: {} (release {})", plain(&s["signal"]), inline(&s["key"]), plain(&s["state"]), inline(&s["release"]));
        }
        let _ = writeln!(o, "\n{}", plain(&flows["note"]));
    }

    let impact = &doc["evidence"]["impact"];
    let _ = writeln!(o, "\n## Impact ({} → {})\n", plain(&impact["window"]["from"]), plain(&impact["window"]["to"]));
    for key in ["occurrences", "sessions", "subjects", "operations"] {
        let _ = writeln!(o, "- {key}: {}", counted(&impact[key]));
    }
    for op in impact["critical_operations"].as_array().into_iter().flatten() {
        let _ = writeln!(o, "- critical operation {}: {}", inline(&op["name"]), inline(&op["outcomes"]));
    }

    let flags = &doc["evidence"]["flags"];
    if flags.is_object() {
        let _ = writeln!(o, "\n## Feature flags — {} (where it occurs, not why)\n", plain(&flags["status"]));
        let _ = writeln!(o, "{}", inline(&flags["summary"]));
        for f in flags["findings"].as_array().into_iter().flatten() {
            let _ = writeln!(
                o,
                "- {} {}={}: {} of {} sessions with it affected, {} of {} with another variant",
                plain(&f["verdict"]),
                inline(&f["flag"]),
                inline(&f["variant"]),
                plain(&f["affected_sessions"]),
                plain(&f["exposed_sessions"]),
                plain(&f["other_affected_sessions"]),
                plain(&f["other_exposed_sessions"])
            );
        }
    }

    let hyp = &doc["hypotheses"];
    let _ = writeln!(o, "\n## Hypotheses — {}\n", plain(&hyp["label"]));
    match hyp["items"].as_array().filter(|i| !i.is_empty()) {
        None => {
            let _ = writeln!(o, "None stored ({}).", inline(&hyp["status"]));
            if let Some(reason) = hyp["reason"].as_str() {
                fenced(&mut o, reason);
            }
        }
        Some(items) => {
            let _ = writeln!(o, "{}\n", plain(&hyp["note"]));
            for h in items {
                let _ = writeln!(
                    o,
                    "{}. confidence **{}** — supporting: {} · contradicting: {}",
                    plain(&h["rank"]),
                    inline(&h["confidence"]),
                    inline(&h["supporting_evidence"]),
                    inline(&h["contradicting_evidence"])
                );
                fenced(
                    &mut o,
                    &format!(
                        "{}\nmissing data: {}\nsuggested checks: {}",
                        plain(&h["statement"]),
                        plain(&h["missing_data"]),
                        plain(&h["suggested_next_checks"])
                    ),
                );
            }
        }
    }

    let _ = writeln!(o, "\n## Test expectations\n");
    bullets(&mut o, &test["regression_test"]["should_assert"]);
    let _ = writeln!(o, "\nExpected: {}", plain(&test["expected"]));
    let repro = &test["reproduction"];
    if repro["ref"].is_string() {
        let _ = writeln!(
            o,
            "\nReproduction recipe: {} · confidence {} · {} step(s) · {}",
            plain(&repro["status"]),
            plain(&repro["confidence"]),
            plain(&repro["steps"]),
            plain(&repro["ref"])
        );
        if repro["reproduction"]["statement"].is_string() {
            let _ = writeln!(o, "\nReproduction: {} ({})", plain(&repro["reproduction"]["statement"]), plain(&repro["reproduction"]["tests_ref"]));
        }
    }
    let _ = writeln!(o, "\nKnown inputs — {}\n", plain(&test["known_inputs"]["note"]));
    let mut inputs = test["known_inputs"].clone();
    if let Some(map) = inputs.as_object_mut() {
        map.remove("note");
    }
    fenced(&mut o, &serde_json::to_string_pretty(&inputs).unwrap_or_default());
    let _ = writeln!(o, "\nNot known:\n");
    bullets(&mut o, &test["unknown"]);

    let constraints = &doc["constraints"];
    let _ = writeln!(o, "\n## Constraints\n\n{}\n\nKnown:\n", plain(&constraints["authority"]));
    bullets(&mut o, &constraints["known"]);
    let _ = writeln!(o, "\nNot known to Argus (find out in the repository, or ask):\n");
    bullets(&mut o, &constraints["unknown"]);

    let ver = &doc["verification"];
    let _ = writeln!(o, "\n## How the fix will be judged\n\n{}\n", plain(&ver["judged_by"]));
    let _ = writeln!(o, "- Fix-carrying releases: {}", plain(&ver["fix_carrying_releases"]));
    let estimate = &ver["required_traffic"]["estimate"];
    let _ = writeln!(
        o,
        "- Traffic needed: {} {} (estimate as of now; pre-fix {} affected in {} exposure). Rule: {}",
        plain(&estimate["required_exposure"]),
        plain(&estimate["basis"]),
        plain(&estimate["pre_fix"]["affected"]),
        plain(&estimate["pre_fix"]["exposure"]),
        plain(&ver["required_traffic"]["rule"])
    );
    for (state, meaning) in ver["states"].as_object().into_iter().flatten() {
        let _ = writeln!(o, "- `{state}`: {}", plain(meaning));
    }
    if ver["current"].is_object() {
        let _ = writeln!(o, "- Current state of the last fix: `{}`", plain(&ver["current"]["state"]));
    }
    let _ = writeln!(o, "\n## Reporting the fix back\n\n{}\n", plain(&ver["report"]["credential"]));
    for step in ver["report"]["steps"].as_array().into_iter().flatten() {
        let _ = writeln!(
            o,
            "- **{}** — when {}: `{} {}` with body `{}`{}",
            plain(&step["step"]),
            plain(&step["when"]),
            plain(&step["method"]),
            plain(&step["path"]),
            step["body"],
            step["effect"].as_str().map(|e| format!(". {e}")).unwrap_or_default()
        );
    }

    let _ = writeln!(o, "\n## Fix attempts so far\n");
    let attempts = doc["fix_attempts"].as_array().map(Vec::as_slice).unwrap_or_default();
    if attempts.is_empty() {
        let _ = writeln!(o, "None reported.");
    }
    for a in attempts {
        let _ = writeln!(o, "- {} — by {} · {}", inline(&a["status_line"]), inline(&a["agent"]), inline(&a["pr_url"]));
        if a["observed"]["state"] == "observed" {
            let _ = writeln!(o, "  - {}", inline(&a["observed"]["statement"]));
        }
    }

    let _ = writeln!(o, "\n## Warnings and uncertainties\n");
    bullets(&mut o, &doc["warnings"]);
    for u in doc["coverage"]["uncertainties"].as_array().into_iter().flatten() {
        let _ = writeln!(o, "- {}", inline(u));
    }
    o
}
