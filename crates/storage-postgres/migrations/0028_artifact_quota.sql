-- Artifact storage quota (G17, docs/adr/0034 §3). Uploaded artifacts of a project take at most
-- its quota of the blob store (`blobs`: one row per distinct sha256 of the project, so a file
-- shared by several builds counts once). An upload that would pass it evicts whole builds
-- (artifact sets), oldest first, builds of releases with recent events last.
--
--   artifacts.state `evicted` : the file's bytes were removed by the quota; lookups answer
--                               "missing" (events wait on the set, a re-upload wakes them).
--   artifact_sets.evicted_at / evicted_reason / evicted_bytes : when, why and how much it freed.

ALTER TABLE artifacts DROP CONSTRAINT artifacts_state_check;
ALTER TABLE artifacts ADD CONSTRAINT artifacts_state_check CHECK (state IN ('missing', 'uploaded', 'invalid', 'evicted'));

ALTER TABLE artifact_sets ADD COLUMN evicted_at timestamptz;
ALTER TABLE artifact_sets ADD COLUMN evicted_reason text;
ALTER TABLE artifact_sets ADD COLUMN evicted_bytes bigint;
