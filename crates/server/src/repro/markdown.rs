//! Markdown rendering of a recipe, and the plain-text test skeleton / manual checklist.
//!
//! Every captured string in a recipe went through `sanitize` (one line, no backticks, no angle
//! brackets), so it can sit in inline code and inside a `//` comment without becoming markup or
//! code. The web skeleton is a runnable Playwright test only where the project's reproduction map
//! covers every step that needs the app's own code; otherwise it is pseudocode with TODOs, and says so.

use serde_json::{Value, json};
use std::fmt::Write;

fn plain(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A value Argus copied from captured text, as inline code. Sanitized text has no backtick; this
/// guards the rendering on its own anyway.
fn code(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        other => format!("`{}`", plain(other).replace('`', "'").replace(['\n', '\r'], " ")),
    }
}

fn observed(failure: &Value) -> String {
    let at = &failure["at"];
    let site = if at.is_object() {
        format!(" at {}:{} ({})", plain(&at["file"]), plain(&at["line"]), plain(&at["function"]))
    } else {
        " (no usable source location)".to_string()
    };
    format!("{}{site}", plain(&failure["exception_type"]))
}

/// A JavaScript single-quoted string literal.
fn js_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace(['\n', '\r'], " "))
}

/// A regular expression literal that matches a route shape's paths (`/api/listings/:id`).
fn route_regex(route: &str) -> String {
    let parts: Vec<String> = route
        .split('/')
        .map(|seg| {
            if seg.starts_with(':') || seg == "*" {
                "[^/]+".to_string()
            } else {
                seg.chars().map(|c| if c.is_ascii_alphanumeric() || "-_~.%".contains(c) { c.to_string() } else { format!("\\{c}") }).collect()
            }
        })
        .collect();
    format!("/^{}$/", parts.join("\\/"))
}

/// One Playwright line for a recorded interaction. Every captured string is a JSON string literal.
fn interaction_line(detail: &Value) -> String {
    use super::generate::js_string;
    let t = &detail["target"];
    let locator = match (t["test_id"].as_str(), t["role"].as_str(), t["name"].as_str(), t["selector"].as_str()) {
        (Some(id), _, _, _) => format!("page.getByTestId({})", js_string(id)),
        (None, Some(role), Some(name), _) => format!("page.getByRole({}, {{ name: {}, exact: true }})", js_string(role), js_string(name)),
        (None, _, Some(name), _) => format!("page.getByLabel({}, {{ exact: true }})", js_string(name)),
        (None, _, None, Some(sel)) => format!("page.locator({})", js_string(sel)),
        _ => "page.locator('body')".to_string(),
    };
    match detail["interaction"].as_str() {
        Some("input") => format!("await {locator}.fill('…');  // TODO: a `{}` value; the session's value is never recorded", plain(&detail["input"]["kind"])),
        Some("key") => format!("await {locator}.press({});", js_string(detail["key"].as_str().unwrap_or("Enter"))),
        Some("submit") => format!("await {locator}.evaluate((f) => f.requestSubmit());"),
        _ => format!("await {locator}.click();"),
    }
}

/// A runnable Playwright test where the project's reproduction map covers every step that needs
/// the app's own code; otherwise pseudocode whose TODOs name the step keys still missing.
fn web_test(steps: &[Value], failure: &Value, preconditions: &Value, data: &[String], map: Option<&Value>) -> Value {
    let actions = map.and_then(|m| m["actions"].as_object());
    let base = map.and_then(|m| m["base_url"].as_str());
    let mapped = |key: Option<&str>| key.and_then(|k| actions.and_then(|a| a.get(k))).and_then(Value::as_str);
    let mut missing: Vec<String> = Vec::new();
    let mut body = String::new();
    let _ = writeln!(body, "  // Preconditions: {} session; entry route {}", plain(&preconditions["authentication"]), plain(&preconditions["entry_route"]));
    if preconditions["authentication"] == "signed_in" {
        let _ = writeln!(body, "  // TODO: sign in with a test account");
        missing.push("sign-in (preconditions.authentication: signed_in)".into());
    }
    for requirement in data {
        let _ = writeln!(body, "  // Data: {requirement}");
    }
    let _ = writeln!(body, "  const pageErrors = [];\n  page.on('pageerror', (e) => pageErrors.push(String((e && e.message) || e)));");
    for s in steps {
        let key = s["key"].as_str();
        let _ = writeln!(body, "\n  // Step {}: {}   [{}]  key: {}", plain(&s["n"]), plain(&s["action"]), plain(&s["evidence_ref"]), plain(&s["key"]));
        let mut todo = |what: String, body: &mut String| {
            let _ = writeln!(body, "  // TODO: {what}");
            missing.push(key.unwrap_or("(no key)").to_string());
        };
        match (s["kind"].as_str().unwrap_or_default(), mapped(key)) {
            (_, Some("")) => {
                let _ = writeln!(body, "  // (happens by itself in this app, says the reproduction map)");
            }
            ("request", trigger) => {
                // A request that got no answer at all (network error, refused, offline) never
                // produces a response to wait for: wait for its failure instead. A route that was
                // not recorded (a host outside the SDK's allow-list) cannot be matched by path.
                let method = js_str(s["detail"]["method"].as_str().unwrap_or("GET"));
                let path = match s["detail"]["route"].as_str() {
                    Some(r) if r.starts_with('/') => format!(" && {}.test(new URL(r.url()).pathname)", route_regex(r)),
                    _ => String::new(),
                };
                let no_answer = s["detail"]["status_code"].as_i64().unwrap_or(0) == 0 && s["outcome"] == "error";
                let wait = if no_answer {
                    format!("page.waitForEvent('requestfailed', (r) => r.method() === {method}{path})")
                } else {
                    format!("page.waitForResponse((r) => r.request().method() === {method}{path})")
                };
                match trigger {
                    Some(code) => {
                        let _ =
                            writeln!(body, "  await Promise.all([{wait}, (async () => {{ {code} }})()]);  // observed: {}", plain(&s["detail"]["status_code"]));
                    }
                    None => todo(
                        format!("the UI action that sends this request, then: await {wait}  — observed: {}", plain(&s["detail"]["status_code"])),
                        &mut body,
                    ),
                }
            }
            ("network_state", None) => {
                let offline = s["detail"]["name"].as_str().is_some_and(|n| n.ends_with("offline"));
                let _ = writeln!(body, "  await page.context().setOffline({offline});");
            }
            ("lifecycle", None) => {
                let _ = writeln!(body, "  // A lifecycle step; not driven by this test (a page load is a cold start).");
            }
            ("interact", None) => {
                let _ = writeln!(body, "  {}", interaction_line(&s["detail"]));
            }
            ("error", None) | ("", None) => {
                let _ = writeln!(body, "  // An earlier error was reported here; decide whether it belongs to the reproduction.");
            }
            ("navigate", None) if base.is_some() && s["n"] == 1 && s["detail"]["to"].as_str().is_some_and(|t| !t.contains(':')) => {
                let _ = writeln!(body, "  await page.goto(BASE_URL + {});", js_str(s["detail"]["to"].as_str().unwrap_or("/")));
            }
            (_, Some(code)) => {
                let _ = writeln!(body, "  {code}");
            }
            ("navigate", None) => {
                todo(format!("go to {} — click through to it, or page.goto with real route parameters", plain(&s["detail"]["to"])), &mut body)
            }
            ("operation", None) => todo(format!("perform the UI action that starts the operation {}", plain(&s["detail"]["operation"])), &mut body),
            (_, None) => todo(format!("perform the UI action that makes the app record {}", plain(&s["detail"]["name"])), &mut body),
        }
    }
    let _ = writeln!(body, "\n  // Observed failure: {}", observed(failure));
    if failure["request"].is_object() {
        let r = &failure["request"];
        let _ = writeln!(body, "  // Failed request: {} {} -> {}", plain(&r["method"]), plain(&r["route"]), plain(&r["status_code"]));
    }
    for c in failure["dependency_calls"].as_array().into_iter().flatten() {
        let _ = writeln!(body, "  // Behind it, on the server: a failed {} call ({})", plain(&c["system"]), plain(&c["error_class"]));
    }
    // What raised it: the last recorded interaction, else only the map can say.
    let failure_key = format!("failure:{}", failure["exception_type"].as_str().unwrap_or("error"));
    let raised_by_interaction = steps.last().is_some_and(|s| s["kind"] == "interact");
    match mapped(Some(&failure_key)).or_else(|| mapped(Some("failure"))) {
        None if raised_by_interaction => {
            let _ = writeln!(body, "  // (the last recorded interaction above is what preceded the failure)");
        }
        Some("") => {}
        Some(code) => {
            let _ = writeln!(body, "  {code}  // key: {failure_key}");
        }
        None => {
            let _ = writeln!(body, "  // TODO: the UI action that raised the failure (not recorded: user interactions are not captured)  key: {failure_key}");
            missing.push(failure_key.clone());
        }
    }
    let message: String = failure["message"].as_str().unwrap_or_default().chars().take(60).collect();
    match (map.and_then(|m| m["failure_assertion"].as_str()), failure["handled"].as_bool()) {
        (Some(assertion), _) => {
            let _ = writeln!(body, "  {assertion}");
        }
        (None, Some(false)) if !message.is_empty() => {
            let _ = writeln!(
                body,
                "  await page.waitForTimeout(1000);\n  assert.ok(pageErrors.some((m) => m.includes({})), `the failure was not reproduced; page errors: ${{JSON.stringify(pageErrors)}}`);",
                js_str(&message)
            );
        }
        _ => {
            let _ = writeln!(
                body,
                "  // TODO: assert the failure (a handled error shows no page error: assert the app's error UI or response)  key: failure_assertion"
            );
            missing.push("failure_assertion".into());
        }
    }
    let runnable = missing.is_empty() && base.is_some();
    let mut t = String::new();
    if runnable {
        let _ = writeln!(t, "// Test generated by Argus from the events of one failing session and this project's reproduction map.");
        let _ = writeln!(t, "// Argus has NOT run it: the failure is reproduced only if this test passes against the app.");
    } else {
        let _ = writeln!(t, "// Reproduction sketch generated by Argus from the events of one failing session.");
        let _ = writeln!(t, "// NOT a runnable test yet: the TODOs need this app's own code — put it in the project's reproduction");
        let _ = writeln!(t, "// map (PUT /api/v1/projects/<project>/settings/repro) under the keys shown, and the base URL.");
    }
    let _ = writeln!(t, "// The steps are what that session did as far as it was recorded; they may not be sufficient.");
    let _ = writeln!(t, "import {{ test }} from '@playwright/test';\nimport assert from 'node:assert/strict';\n");
    let _ = writeln!(t, "const BASE_URL = process.env.BASE_URL ?? {};\n", js_str(base.unwrap_or("http://localhost:3000")));
    let _ = writeln!(t, "test('reproduce the failure Argus observed', async ({{ page }}) => {{");
    t.push_str(&body);
    let _ = writeln!(t, "}});");
    missing.sort();
    missing.dedup();
    if runnable {
        json!({ "kind": "playwright_test", "missing_keys": missing,
                "notice": "A Playwright test built from recorded events and this project's reproduction map. Argus never ran it: a failure counts as reproduced only when this test passes against the app.", "text": t })
    } else {
        json!({ "kind": "playwright_pseudocode", "missing_keys": missing,
                "notice": "Pseudocode with TODOs, generated from recorded events. It does not run as it is and was never executed; `missing_keys` are the reproduction-map entries that would make it a runnable test.", "text": t })
    }
}

/// A Playwright test or sketch for a web session, a manual checklist for a mobile one, nothing
/// for a server. Argus runs none of them.
pub(crate) fn skeleton(platform: Option<&str>, steps: &[Value], failure: &Value, preconditions: &Value, data: &[String], map: Option<&Value>) -> Value {
    let mut t = String::new();
    match platform {
        Some("web") => web_test(steps, failure, preconditions, data, map),
        Some("ios" | "android") => {
            let _ = writeln!(t, "Manual reproduction checklist, generated by Argus from the events of one failing session.");
            let _ = writeln!(t, "The steps are what that session did as far as it was recorded; they may not be sufficient.\n");
            let _ = writeln!(t, "- [ ] Install the build named under `environment` on a device of that class.");
            let _ =
                writeln!(t, "- [ ] Preconditions: {} session; first screen {}.", plain(&preconditions["authentication"]), plain(&preconditions["entry_route"]));
            for requirement in data {
                let _ = writeln!(t, "- [ ] Data: {requirement}");
            }
            for s in steps {
                let repeat = s["repeat"].as_u64().filter(|n| *n > 1).map(|n| format!(" (×{n})")).unwrap_or_default();
                let _ = writeln!(t, "- [ ] {}. {}{repeat}   [{}]", plain(&s["n"]), plain(&s["action"]), plain(&s["evidence_ref"]));
            }
            let _ = writeln!(t, "- [ ] Expect to observe: {}", observed(failure));
            json!({ "kind": "manual_checklist", "notice": "A checklist for a person with a device, generated from recorded events. It was never executed.", "text": t })
        }
        _ => Value::Null,
    }
}

fn bullets(o: &mut String, items: &Value) {
    for item in items.as_array().into_iter().flatten() {
        let _ = writeln!(o, "- {}", plain(item));
    }
}

pub(crate) fn render(doc: &Value) -> String {
    let mut o = String::new();
    let source = &doc["source"];
    let title = match source["issue_short_id"].as_u64() {
        Some(short) => format!("issue #{short}"),
        None => format!("session {}", plain(&source["session_id"])),
    };
    let _ = writeln!(o, "# Argus reproduction recipe: {title}\n");
    let _ = writeln!(
        o,
        "Schema `{}` v{} · generated {} · project {} · session `{}` · failing event `{}`\n",
        plain(&doc["schema"]),
        plain(&doc["schema_version"]),
        plain(&doc["generated_at"]),
        plain(&doc["project"]["slug"]),
        plain(&source["session_id"]),
        plain(&source["failure_event_id"])
    );
    let _ = writeln!(o, "> **Not a replay.** {}\n", plain(&doc["not_a_replay"]));
    let _ = writeln!(o, "> **Untrusted content.** {}\n", plain(&doc["untrusted"]["notice"]));

    if doc["status"] == "no_usable_recipe" {
        let _ = writeln!(o, "## No usable recipe\n\n{}\n", plain(&doc["reason"]));
    }
    let _ = writeln!(o, "## Confidence: {}\n", plain(&doc["confidence"]["level"]).to_uppercase());
    bullets(&mut o, &doc["confidence"]["reasons"]);

    let env = &doc["environment"];
    let _ = writeln!(o, "\n## Environment\n");
    let _ = writeln!(o, "- Platform: {} ({})", code(&env["platform"]), plain(&env["runtime_class"]));
    let _ = writeln!(o, "- Release: {} · environment: {}", code(&env["release"]), code(&env["environment"]));
    let _ = writeln!(
        o,
        "- OS: {} {} · device: {} {}",
        code(&env["os"]["name"]),
        code(&env["os"]["version"]),
        code(&env["device_class"]["model"]),
        code(&env["device_class"]["arch"])
    );
    let _ = writeln!(o, "- App: version {} · build {} · update {}", code(&env["app"]["version"]), code(&env["app"]["build"]), code(&env["app"]["update_id"]));
    let _ = writeln!(
        o,
        "- Exact build: artifact set {} ({}) · commit {}",
        code(&env["build"]["artifact_set_id"]),
        plain(&env["build"]["artifact_set_status"]),
        code(&env["build"]["git_sha"])
    );
    // A captured slot shows its value, the others their status.
    let slot = |v: &Value| match (v["status"].as_str(), v["value"].is_string(), v["name"].is_string()) {
        (Some("captured"), true, _) => code(&v["value"]),
        (Some("captured"), _, true) => format!("{} {}", code(&v["name"]), plain(&v["major_version"])).trim_end().to_string(),
        _ => plain(&v["status"]),
    };
    let _ = writeln!(
        o,
        "- Feature flags: {} · locale: {} · timezone: {} · browser: {} · connection: {}",
        plain(&env["feature_flags"]["status"]),
        slot(&env["locale"]),
        slot(&env["timezone"]),
        slot(&env["browser"]),
        slot(&env["connection"])
    );
    for f in env["feature_flags"]["flags"].as_array().into_iter().flatten() {
        let _ = writeln!(o, "  - flag {} = {}", code(&f["flag"]), code(&f["variant"]));
    }
    let changes = env["network_changes"]["changes"].as_array().map(Vec::as_slice).unwrap_or_default();
    if changes.is_empty() {
        let _ = writeln!(o, "- Network state changes: {}", plain(&env["network_changes"]["status"]));
    } else {
        let list: Vec<String> = changes.iter().map(|c| code(&c["state"])).collect();
        let _ = writeln!(o, "- Network state changes: {}", list.join(" → "));
    }

    let pre = &doc["preconditions"];
    let _ = writeln!(o, "\n## Preconditions\n");
    let _ = writeln!(o, "- Authentication: {} — {}", plain(&pre["authentication"]), plain(&pre["authentication_note"]));
    let _ = writeln!(o, "- Entry route: {}", code(&pre["entry_route"]));
    let routes: Vec<String> = pre["prior_navigation"].as_array().into_iter().flatten().map(code).collect();
    if !routes.is_empty() {
        let _ = writeln!(o, "- Routes visited: {}", routes.join(" → "));
    }

    let steps = doc["steps"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !steps.is_empty() {
        let _ = writeln!(o, "\n## Steps (oldest first)\n");
    }
    for s in steps {
        let mut notes: Vec<String> = Vec::new();
        notes.extend(s["outcome"].as_str().map(|v| format!("outcome {v}")));
        notes.extend(s["repeat"].as_u64().filter(|n| *n > 1).map(|n| format!("×{n}")));
        notes.extend(s["collapsed"].as_str().map(|_| "poll, merged".to_string()));
        notes.push(plain(&s["relation_to_failure"]).replace('_', " "));
        match s["in_all_compared_sessions"].as_bool() {
            Some(true) => notes.push("in every compared session".into()),
            Some(false) => notes.push("not in every compared session".into()),
            None => {}
        }
        let _ = writeln!(o, "{}. {} — {} · {}", plain(&s["n"]), plain(&s["action"]), notes.join(" · "), plain(&s["evidence_ref"]));
    }

    let failure = &doc["failure"];
    let _ = writeln!(o, "\n## Observed failure\n");
    if failure.is_object() {
        let _ = writeln!(
            o,
            "- {} · handled: {} · mechanism: {} · {}",
            code(&failure["exception_type"]),
            plain(&failure["handled"]),
            code(&failure["mechanism"]),
            plain(&failure["evidence_ref"])
        );
        let _ = writeln!(o, "- Message: {}", code(&failure["message"]));
        if failure["at"].is_object() {
            let at = &failure["at"];
            let _ = writeln!(o, "- At: {}:{} in {} ({})", code(&at["file"]), plain(&at["line"]), code(&at["function"]), plain(&at["resolution"]));
        } else {
            let _ = writeln!(o, "- At: unknown — {}", plain(&failure["at_note"]));
        }
        if failure["request"].is_object() {
            let r = &failure["request"];
            let linked = if r["linked_by"] == "error_span" {
                "the request the error came from: the error carries its trace and span id"
            } else if r["linked_to_failure"] == true {
                "linked to the failure by an identifier"
            } else {
                "the last failed request before it; no identifier links them"
            };
            let _ = writeln!(
                o,
                "- Failed request: {} {} → {} ({linked}) · {}",
                code(&r["method"]),
                code(&r["route"]),
                plain(&r["status_code"]),
                plain(&r["evidence_ref"])
            );
        }
    } else {
        let _ = writeln!(o, "No failing event.");
    }
    let expected = &doc["expected"];
    let _ = writeln!(o, "\n## Expected behaviour — {}\n", plain(&expected["status"]));
    let _ = writeln!(o, "{}", if expected["statement"].is_string() { plain(&expected["statement"]) } else { plain(&expected["basis"]) });

    let _ = writeln!(o, "\n## Data requirements\n");
    if doc["data_requirements"].as_array().is_none_or(Vec::is_empty) {
        let _ = writeln!(o, "None could be derived.");
    }
    bullets(&mut o, &doc["data_requirements"]);

    let variation = &doc["variation"];
    let _ = writeln!(o, "\n## Variation across failing sessions — {}\n", plain(&variation["status"]));
    let _ = writeln!(o, "{}", plain(&variation["note"]));
    for (label, key) in [("Common", "common_steps"), ("Incidental", "incidental_steps")] {
        let items: Vec<String> =
            variation[key].as_array().into_iter().flatten().map(|s| format!("{} (step {})", plain(&s["action"]), plain(&s["n"]))).collect();
        if !items.is_empty() {
            let _ = writeln!(o, "\n{label}: {}", items.join("; "));
        }
    }

    let _ = writeln!(o, "\n## What is not known\n");
    bullets(&mut o, &doc["unknown"]);

    let _ = writeln!(o, "\n## Reproduced: {}\n\n{}", plain(&doc["reproduction"]["status"]).replace('_', " "), plain(&doc["reproduction"]["statement"]));
    if let Some(text) = doc["test_skeleton"]["text"].as_str() {
        let _ = writeln!(o, "\n## Test skeleton — {}\n\n{}\n", plain(&doc["test_skeleton"]["kind"]), plain(&doc["test_skeleton"]["notice"]));
        if let Some(keys) = doc["test_skeleton"]["missing_keys"].as_array().filter(|k| !k.is_empty()) {
            let keys: Vec<String> = keys.iter().map(code).collect();
            let _ = writeln!(o, "Missing in the project's reproduction map: {}\n", keys.join(", "));
        }
        // Captured text has no backtick after sanitizing; the fence is longer than any run regardless.
        let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        let _ = writeln!(o, "{fence}text\n{}\n{fence}", text.trim_end_matches('\n'));
    }
    let _ = writeln!(o, "\n## Warnings\n");
    bullets(&mut o, &doc["warnings"]);
    o
}
