//! A reported fix commit seen in a release's commit range.
//!
//! A fix attempt (ADR 0010) is a reporter's statement: "this commit fixes the issue", "it was
//! merged", "it is in release R". Argus cannot check any of that against a repository. What it
//! can do is notice the commit in the range a release's build uploaded: then "the fix commit is
//! in release R" is something Argus observed, and the answer says which of the two it is.
//!
//! Computed at read time from the stored commit data; nothing is written and the attempt's
//! state is never changed by an observation.

use argus_storage_postgres::Tx;
use argus_storage_postgres::commits as store;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::ApiResult;

/// Builds followed backwards from the reported release when looking for the commit.
const MAX_CHAIN_LINKS: usize = 20;

fn usable(sha: Option<&str>) -> Option<&str> {
    sha.filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether `release` is seen to contain `sha`: its build, or one of the builds its range was
/// based on, listed the commit. `false` is "not seen", never "seen not to": the chain of builds
/// ends somewhere, and a commit older than its end is contained without being listed.
async fn release_contains(tx: &mut Tx, project_id: Uuid, release: &str, sha: &str) -> ApiResult<bool> {
    let Some(mut set) = store::get_set(tx, project_id, release).await? else { return Ok(false) };
    let mut chain = vec![set.release.clone()];
    while chain.len() < MAX_CHAIN_LINKS {
        if set.head_sha == sha {
            return Ok(true);
        }
        let next = match &set.base_sha {
            Some(base) => store::sets_by_head(tx, project_id, base).await?.into_iter().find(|s| !chain.contains(&s.release)),
            None => None,
        };
        match next {
            Some(n) => {
                chain.push(n.release.clone());
                set = n;
            }
            None => break,
        }
    }
    Ok(store::commit_listed_in(tx, project_id, sha, &chain).await?)
}

/// What Argus saw of a fix attempt's commit. `commit_sha` is the head of the change,
/// `merge_commit_sha` what a squash or merge produced; either may be in a release's range.
pub(crate) async fn observation(
    tx: &mut Tx,
    project_id: Uuid,
    commit_sha: Option<&str>,
    merge_commit_sha: Option<&str>,
    reported_release: Option<&str>,
) -> ApiResult<Value> {
    let candidates = [("merge_commit_sha", usable(merge_commit_sha)), ("commit_sha", usable(commit_sha))];
    if candidates.iter().all(|(_, sha)| sha.is_none()) {
        return Ok(json!({ "state": "not_observable", "commit": null, "releases": [], "first_release": null,
                          "reported_release": reported_release, "reported_release_confirmed": null,
                          "statement": "The attempt names no commit, so Argus cannot look for it in a release's commit range: merge and release are the reporter's statement." }));
    }
    for (field, sha) in candidates {
        let Some(sha) = sha else { continue };
        let sightings = store::releases_listing_commit(tx, project_id, &sha.to_ascii_lowercase()).await?;
        let Some(first) = sightings.first() else { continue };
        let full = first.sha.clone();
        let confirmed = match reported_release {
            Some(r) if sightings.iter().any(|s| s.release == r) => Some(true),
            Some(r) => Some(release_contains(tx, project_id, r, &full).await?),
            None => None,
        };
        let short = &full[..10.min(full.len())];
        let statement = match (reported_release, confirmed) {
            (Some(r), Some(true)) => format!(
                "Observed: the build of release {r} (or a build it is based on) listed commit {short}. That the fix is in {r} is no longer only the reporter's statement."
            ),
            (Some(r), _) => format!(
                "Observed commit {short} in release {}. For the reported release {r} it is not confirmed: its build and the builds it is based on, as far as Argus can follow them, do not list the commit — that {r} carries the fix remains the reporter's statement.",
                first.release
            ),
            (None, _) => format!("Observed: the build of release {} listed commit {short}. No release has been reported for the attempt yet.", first.release),
        };
        return Ok(json!({
            "state": "observed", "commit": full, "matched": field, "ref": format!("commit:{full}"),
            "first_release": first.release, "releases": sightings,
            "reported_release": reported_release, "reported_release_confirmed": confirmed,
            "statement": statement,
        }));
    }
    Ok(json!({ "state": "not_observed", "commit": null, "releases": [], "first_release": null,
               "reported_release": reported_release, "reported_release_confirmed": null,
               "statement": "No release's build has listed the reported commit so far (it is not released yet, the release uploads no commit data, or the commit was squashed or rebased into another id): merge and release remain the reporter's statement." }))
}

/// Adds `observed` to a stored fix attempt.
pub(crate) async fn observe_attempt(tx: &mut Tx, project_id: Uuid, attempt: &mut Value) -> ApiResult<()> {
    let o = observation(tx, project_id, attempt["commit_sha"].as_str(), attempt["merge_commit_sha"].as_str(), attempt["release"].as_str()).await?;
    attempt["observed"] = o;
    Ok(())
}

/// Marks, in a fix-verification answer, whether the release that is being measured is known
/// to carry the fix commit (`observed`) or only said to (`reported`).
pub(crate) async fn observe_fix(tx: &mut Tx, project_id: Uuid, verification: &mut Value) -> ApiResult<()> {
    if !verification["fix_attempt"].is_object() {
        return Ok(());
    }
    let a = verification["fix_attempt"].clone();
    let o = observation(tx, project_id, a["commit_sha"].as_str(), a["merge_commit_sha"].as_str(), a["release"].as_str()).await?;
    verification["fix_release_basis"] = json!(if o["reported_release_confirmed"] == true { "observed" } else { "reported" });
    verification["fix_attempt"]["observed"] = o;
    Ok(())
}
