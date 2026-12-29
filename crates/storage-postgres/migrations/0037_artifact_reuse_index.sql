-- Registering a build looks up, per file, the newest stored copy of the same bytes
-- (`artifacts::REUSE_VERIFIED_SQL`). An unchanged file has one row per build that carried it, so
-- an index on (project_id, sha256) still reads every one of those builds; in this order the
-- newest stored copy is the first entry.
--
-- It replaces that index instead of joining it: the planner expects one match per file either
-- way and picked the old one (artifact_quota.rs counts the rows). Not limited to `uploaded` rows,
-- so whatever used the old index (by project, or by project and sha256) finds the same prefix.
CREATE INDEX artifacts_reuse ON artifacts (project_id, sha256, kind, state, uploaded_at DESC NULLS LAST);
DROP INDEX artifacts_project_sha;
