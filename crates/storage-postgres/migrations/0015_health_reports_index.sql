-- Coverage of an investigation (docs/adr/0014) asks what the runtime that reported an error
-- said about itself: its newest `sdk.health` reports. Server runtimes have no session, so the
-- lookup is by runtime id. Health reports are a few rows per runtime and hour: the partial
-- index stays small and costs nothing for every other event kind.
CREATE INDEX events_health_runtime ON events (tenant_id, project_id, runtime_id, occurred_at DESC)
  WHERE kind = 'health' AND runtime_id IS NOT NULL;
