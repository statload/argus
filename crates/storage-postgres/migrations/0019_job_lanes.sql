-- Job lanes, dead-letter bookkeeping (docs/adr/0019).
--
-- Every job belongs to one lane; a worker gives each lane slots of its own, so slow jobs of one
-- kind (symbolication, triage, alert delivery, background evaluation) cannot occupy the slots
-- event processing needs. The lane is a pure function of the job, so no insert site changes and
-- the table is not rewritten: the claim of one lane uses an expression index.
-- `argus_storage_postgres::jobs::Lane::of` is the same mapping in Rust (kept equal by a test).

CREATE FUNCTION argus_job_lane(kind text, payload jsonb) RETURNS text
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
  SELECT CASE
    WHEN kind = 'process_event' AND payload->>'kind' IN ('error', 'crash') THEN 'symbolication'
    WHEN kind = 'process_event' THEN 'event'
    WHEN kind = 'deliver_alert' THEN 'alert'
    WHEN kind = 'triage_issue' THEN 'triage'
    ELSE 'background'
  END
$$;
GRANT EXECUTE ON FUNCTION argus_job_lane(text, jsonb) TO argus_app;

CREATE INDEX jobs_claim_lane ON jobs (argus_job_lane(kind, payload), run_at, id) WHERE state = 'queued';

-- When a job was dead-lettered (NULL for jobs that died before this migration), and how often
-- someone re-ran it from the dead letters.
ALTER TABLE jobs ADD COLUMN dead_at timestamptz, ADD COLUMN reruns int NOT NULL DEFAULT 0;
