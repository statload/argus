//! A deleted subject's text in issue-level and rollup text (G17, docs/adr/0034 §2).
//!
//! Issue titles, culprits, fingerprint components and alert payloads are written once, from the
//! first event of an issue, and outlive every event. When a subject is deleted the server knows
//! which of that text is the subject's by two rules, applied in `maintenance::delete_subject`:
//!
//! 1. **Identifiers.** The subject id and the ids of its sessions are replaced by `[deleted]`
//!    wherever they occur in issue-level text of the project: `issues.title` / `culprit` /
//!    `error_type`, `issue_fingerprints.components`, every string of a stored alert payload
//!    (`alert_deliveries.payload`) and of a stored flood alert (`flood_windows.alert_detail`).
//! 2. **Texts of the deleted events.** Before the subject's error events are deleted, the title
//!    and culprit each of them would give its issue are computed exactly as grouping computes
//!    them (`fingerprint::compute_version` over the stored derived frames, with the grouping
//!    version the event was grouped with, docs/adr/0035). An issue whose title (or
//!    culprit) equals one of those came from — or is indistinguishable from — the subject's
//!    events: it is derived again from the oldest event of the issue that remains, or, when none
//!    remains, replaced by a neutral `<type>: [deleted]` (culprit: none). A fingerprint that no
//!    remaining event carries had only the subject's events: its text-bearing components
//!    (`msg:`, `code:`, `route:`, `procedure:`, `name:`, `custom:`, `frame:`, `exit:`) become `<key>:[deleted]`;
//!    `type:`, `platform:` and `provisional` stay. Alert payloads of the touched issues show the
//!    cleaned title and culprit.
//!
//! The fingerprint hash is never changed (grouping stays stable: a later event of the same
//! fingerprint joins the same issue). Text is kept only where a retained event of someone else
//! proves it is theirs too; when retention already removed the others' events it cannot be
//! proven, and the text goes (privacy over display).

use std::collections::{BTreeSet, HashMap};

use argus_domain::derived::Derived;
use argus_domain::fingerprint::{self, Hints};
use argus_domain::wire::Event;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// What replaces a deleted subject's text.
pub const DELETED: &str = "[deleted]";

/// Title and culprit as grouping gives them to an event's issue, `None` when the stored event can
/// no longer be read (its derived view is missing or from an older schema). `version` is the
/// event's own grouping version (`error_events.grouping_version`; NULL with a fingerprint = 1):
/// the culprit of a provisional frame depends on it.
fn texts_of(payload: &Value, derived: Option<&Value>, platform: Option<&str>, version: i32) -> Option<(String, Option<String>)> {
    let derived: Derived = serde_json::from_value(derived?.clone()).ok()?;
    let event: Event = serde_json::from_value(payload.clone()).ok()?;
    let hints = Hints::of_event(&event, platform);
    let (fp, _) = fingerprint::compute_version(&derived, &hints, version);
    Some((fp.title, fp.culprit))
}

/// The version an event was grouped with, as the worker reads it (`ErrorEventRow::grouped_with`).
fn version_of(r: &sqlx::postgres::PgRow) -> i32 {
    match (r.get::<Option<i32>, _>("grouping_version"), r.get::<Option<String>, _>("fingerprint")) {
        (Some(v), _) => v,
        (None, Some(_)) => 1,
        (None, None) => fingerprint::GROUPING_VERSION,
    }
}

/// The subject's texts, collected before its events are deleted.
#[derive(Debug, Default)]
pub struct SubjectTexts {
    /// Identifiers to replace everywhere: the subject id and its session ids.
    pub needles: Vec<String>,
    /// Per issue: the titles and culprits the subject's events would give it.
    titles: HashMap<Uuid, BTreeSet<String>>,
    culprits: HashMap<Uuid, BTreeSet<String>>,
    /// Fingerprints the subject's error events carried.
    fingerprints: BTreeSet<String>,
}

pub async fn collect(tx: &mut Tx, project_id: Uuid, subject_id: &str, sessions: &[Uuid]) -> Result<SubjectTexts> {
    let mut out = SubjectTexts { needles: vec![subject_id.to_string()], ..Default::default() };
    out.needles.extend(sessions.iter().map(Uuid::to_string));
    let rows = sqlx::query(
        "SELECT issue_id, fingerprint, grouping_version, payload, derived, platform FROM error_events
         WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3)) AND (issue_id IS NOT NULL OR fingerprint IS NOT NULL)",
    )
    .bind(project_id)
    .bind(subject_id)
    .bind(sessions)
    .fetch_all(&mut **tx)
    .await?;
    for r in rows {
        if let Some(fp) = r.get::<Option<String>, _>("fingerprint") {
            out.fingerprints.insert(fp);
        }
        let Some(issue) = r.get::<Option<Uuid>, _>("issue_id") else { continue };
        if let Some((title, culprit)) =
            texts_of(&r.get("payload"), r.get::<Option<Value>, _>("derived").as_ref(), r.get::<Option<String>, _>("platform").as_deref(), version_of(&r))
        {
            out.titles.entry(issue).or_default().insert(title);
            if let Some(c) = culprit {
                out.culprits.entry(issue).or_default().insert(c);
            }
        }
    }
    Ok(out)
}

fn replace_needles(s: &str, needles: &[String]) -> String {
    let mut out = s.to_string();
    for n in needles.iter().filter(|n| !n.is_empty()) {
        if out.contains(n.as_str()) {
            out = out.replace(n.as_str(), DELETED);
        }
    }
    out
}

/// Every string of a JSON value: exact `from → to` replacements, then the identifiers.
fn clean_json(v: &mut Value, exact: &[(String, String)], needles: &[String]) -> bool {
    match v {
        Value::String(s) => {
            let mut next = s.clone();
            for (from, to) in exact {
                if !from.is_empty() && next.contains(from.as_str()) {
                    next = next.replace(from.as_str(), to);
                }
            }
            let next = replace_needles(&next, needles);
            let changed = next != *s;
            *s = next;
            changed
        }
        Value::Array(a) => a.iter_mut().fold(false, |c, x| clean_json(x, exact, needles) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| clean_json(x, exact, needles) | c),
        _ => false,
    }
}

/// A fingerprint component that only the subject's events had: its value is removed, its key kept.
fn redact_component(c: &str) -> String {
    match c.split_once(':') {
        Some(("type" | "platform", _)) => c.to_string(),
        Some((key, _)) => format!("{key}:{DELETED}"),
        None => c.to_string(),
    }
}

/// What the cleaning changed, for the deletion request's detail.
#[derive(Debug, Default, Clone, Copy, serde::Serialize)]
pub struct Cleaned {
    pub issue_titles_rederived: u64,
    pub issue_titles_neutralized: u64,
    pub fingerprints_redacted: u64,
    pub alert_payloads_cleaned: u64,
    pub flood_records_cleaned: u64,
}

/// Applies both rules after the subject's events, occurrences and sessions are gone.
pub async fn clean(tx: &mut Tx, project_id: Uuid, texts: &SubjectTexts, affected: &[Uuid]) -> Result<Cleaned> {
    let mut report = Cleaned::default();
    let patterns: Vec<String> = texts.needles.iter().map(|n| format!("%{}%", like_escape(n))).collect();
    // Issues touched by the deleted events, and any issue whose text names an identifier.
    let mut issues: BTreeSet<Uuid> = affected.iter().copied().collect();
    issues.extend(texts.titles.keys().copied());
    let named: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND (title LIKE ANY($2) OR culprit LIKE ANY($2) OR error_type LIKE ANY($2))")
            .bind(project_id)
            .bind(&patterns)
            .fetch_all(&mut **tx)
            .await?;
    issues.extend(named);

    // (old, new) issue texts: alert payloads that quoted them are rewritten below.
    let mut rewrites: HashMap<Uuid, Vec<(String, String)>> = HashMap::new();
    for issue in &issues {
        let Some(r) = sqlx::query("SELECT title, culprit, error_type FROM issues WHERE project_id = $1 AND id = $2 FOR UPDATE")
            .bind(project_id)
            .bind(issue)
            .fetch_optional(&mut **tx)
            .await?
        else {
            continue;
        };
        let (title, culprit, error_type): (String, Option<String>, Option<String>) = (r.get("title"), r.get("culprit"), r.get("error_type"));
        let subject_title = texts.titles.get(issue).is_some_and(|t| t.contains(&title));
        let subject_culprit = culprit.as_ref().is_some_and(|c| texts.culprits.get(issue).is_some_and(|t| t.contains(c)));
        let remaining = if subject_title || subject_culprit {
            let row = sqlx::query(
                "SELECT payload, derived, platform, fingerprint, grouping_version FROM error_events
                 WHERE project_id = $1 AND issue_id = $2 AND derived IS NOT NULL ORDER BY received_at LIMIT 1",
            )
            .bind(project_id)
            .bind(issue)
            .fetch_optional(&mut **tx)
            .await?;
            row.and_then(|r| {
                texts_of(&r.get("payload"), r.get::<Option<Value>, _>("derived").as_ref(), r.get::<Option<String>, _>("platform").as_deref(), version_of(&r))
            })
        } else {
            None
        };
        let error_type_clean = error_type.as_deref().map(|t| replace_needles(t, &texts.needles));
        let neutral = match error_type_clean.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => format!("{t}: {DELETED}"),
            None => DELETED.to_string(),
        };
        let new_title = match (subject_title, &remaining) {
            (true, Some((t, _))) => {
                report.issue_titles_rederived += 1;
                replace_needles(t, &texts.needles)
            }
            (true, None) => {
                report.issue_titles_neutralized += 1;
                neutral
            }
            (false, _) => replace_needles(&title, &texts.needles),
        };
        let new_culprit = match (subject_culprit, &remaining) {
            (true, Some((_, c))) => c.as_deref().map(|c| replace_needles(c, &texts.needles)),
            (true, None) => None,
            (false, _) => culprit.as_deref().map(|c| replace_needles(c, &texts.needles)),
        };
        if new_title != title || new_culprit != culprit || error_type_clean != error_type {
            sqlx::query("UPDATE issues SET title = $3, culprit = $4, error_type = $5 WHERE project_id = $1 AND id = $2")
                .bind(project_id)
                .bind(issue)
                .bind(&new_title)
                .bind(&new_culprit)
                .bind(&error_type_clean)
                .execute(&mut **tx)
                .await?;
            let mut pairs = vec![(title.clone(), new_title.clone())];
            if let Some(c) = &culprit {
                pairs.push((c.clone(), new_culprit.clone().unwrap_or_default()));
            }
            rewrites.insert(*issue, pairs);
        }
    }

    // Fingerprint components: redacted where only the subject's events had the fingerprint;
    // identifiers replaced everywhere. The hash stays.
    let fps = sqlx::query(
        "SELECT f.fingerprint, f.components,
                EXISTS (SELECT 1 FROM error_events e WHERE e.project_id = f.project_id AND e.fingerprint = f.fingerprint) AS kept
         FROM issue_fingerprints f
         WHERE f.project_id = $1 AND (f.fingerprint = ANY($2) OR f.issue_id = ANY($3) OR f.components::text LIKE ANY($4))",
    )
    .bind(project_id)
    .bind(texts.fingerprints.iter().cloned().collect::<Vec<_>>())
    .bind(issues.iter().copied().collect::<Vec<_>>())
    .bind(&patterns)
    .fetch_all(&mut **tx)
    .await?;
    for r in fps {
        let hash: String = r.get("fingerprint");
        let components: Value = r.get("components");
        let only_subject = texts.fingerprints.contains(&hash) && !r.get::<bool, _>("kept");
        let next: Vec<Value> = components
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let s = c.as_str().unwrap_or_default();
                let s = if only_subject { redact_component(s) } else { s.to_string() };
                Value::String(replace_needles(&s, &texts.needles))
            })
            .collect();
        let next = Value::Array(next);
        if next != components {
            sqlx::query("UPDATE issue_fingerprints SET components = $3 WHERE project_id = $1 AND fingerprint = $2")
                .bind(project_id)
                .bind(&hash)
                .bind(&next)
                .execute(&mut **tx)
                .await?;
            report.fingerprints_redacted += 1;
        }
    }

    // Stored alert payloads: of the touched issues (their title / culprit as rewritten), and any
    // payload naming an identifier (a flood alert names a subject).
    let rewritten: Vec<Uuid> = rewrites.keys().copied().collect();
    let deliveries =
        sqlx::query("SELECT id, issue_id, payload FROM alert_deliveries WHERE project_id = $1 AND (issue_id = ANY($2) OR payload::text LIKE ANY($3))")
            .bind(project_id)
            .bind(&rewritten)
            .bind(&patterns)
            .fetch_all(&mut **tx)
            .await?;
    for r in deliveries {
        let mut payload: Value = r.get("payload");
        let exact = r.get::<Option<Uuid>, _>("issue_id").and_then(|i| rewrites.get(&i)).cloned().unwrap_or_default();
        if clean_json(&mut payload, &exact, &texts.needles) {
            sqlx::query("UPDATE alert_deliveries SET payload = $2 WHERE id = $1").bind(r.get::<Uuid, _>("id")).bind(&payload).execute(&mut **tx).await?;
            report.alert_payloads_cleaned += 1;
        }
    }
    let floods =
        sqlx::query("SELECT window_start, alert_detail FROM flood_windows WHERE project_id = $1 AND subject_id = '' AND alert_detail::text LIKE ANY($2)")
            .bind(project_id)
            .bind(&patterns)
            .fetch_all(&mut **tx)
            .await?;
    for r in floods {
        let mut detail: Value = r.get("alert_detail");
        if clean_json(&mut detail, &[], &texts.needles) {
            sqlx::query("UPDATE flood_windows SET alert_detail = $3 WHERE project_id = $1 AND window_start = $2 AND subject_id = ''")
                .bind(project_id)
                .bind(r.get::<chrono::DateTime<chrono::Utc>, _>("window_start"))
                .bind(&detail)
                .execute(&mut **tx)
                .await?;
            report.flood_records_cleaned += 1;
        }
    }
    Ok(report)
}

/// `LIKE` treats `%`, `_` and `\` specially; a subject id may contain them.
fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn components_keep_their_keys_and_identifiers_go_everywhere() {
        assert_eq!(redact_component("msg:segfault near Zeynep"), "msg:[deleted]");
        assert_eq!(redact_component("type:SIGSEGV"), "type:SIGSEGV");
        assert_eq!(redact_component("platform:ios"), "platform:ios");
        assert_eq!(redact_component("provisional"), "provisional");
        let mut v = json!({ "issue": { "title": "E: failed for u-1" }, "text": "New issue in app #3: E: failed for u-1", "n": 3, "list": ["x u-1 y"] });
        let exact = vec![("E: failed for u-1".to_string(), "E: [deleted]".to_string())];
        assert!(clean_json(&mut v, &exact, &["u-1".to_string()]));
        assert_eq!(v, json!({ "issue": { "title": "E: [deleted]" }, "text": "New issue in app #3: E: [deleted]", "n": 3, "list": ["x [deleted] y"] }));
        assert!(!clean_json(&mut v, &exact, &["u-1".to_string()]), "idempotent");
        assert_eq!(like_escape("a_b%c"), "a\\_b\\%c");
    }
}
