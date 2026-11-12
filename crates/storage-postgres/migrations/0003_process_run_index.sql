-- Crash reports are correlated with the events of the run that crashed (e.g. a native
-- RCTFatalException report and the fatal JS error it wraps).
CREATE INDEX events_process_run ON events (tenant_id, project_id, process_run_id, occurred_at) WHERE process_run_id IS NOT NULL;
