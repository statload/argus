-- A build serves every release whose errors name it (docs/adr/0038 §10, 2026-11-15):
-- the same image deployed again for a later commit, a rollback, a promotion under another name.
-- The artifact storage quota (docs/adr/0034 §3) protected a build only while the release it was
-- uploaded for had recent events, so the build a newer release still runs could be evicted as
-- the build of an old release.
--
--   artifact_sets.last_named_at : the last time an error event of any release named this set
--                                 (the worker, at most about once an hour per set). A set named
--                                 within `protect_active_days` is in use: evicted only after the
--                                 builds nobody uses, like one of an active release.

ALTER TABLE artifact_sets ADD COLUMN last_named_at timestamptz;
