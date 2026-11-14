-- Issue priority (docs/adr/0037): urgent / high / medium / low for every open issue, with the
-- reasons as data, computed by the worker where the facts change — never on a read.
--
--   issues.priority          : the level; NULL = no priority (resolved, merged, or not assessed yet).
--   issues.priority_rank     : 3 urgent … 0 low, -1 none: the list's sort key (index below).
--   issues.priority_rule     : the rule version that made it (`argus_domain::priority::RULE_VERSION`).
--   issues.priority_reasons  : [{code, text, value}], the deciding reason first.
--   issues.priority_summary  : the one sentence the list shows.
--   issues.priority_facts    : the facts the filters read (breaks_flow, new_in_release, …) and the
--                              inputs that are expensive to read again (evidence limit, suspects),
--                              with when they were read.
--   issues.priority_since    : when the issue reached its current level.
--   issues.priority_dirty    : something the rule reads changed since the last assessment (a new
--                              occurrence, a verdict, a state change, a triage result, a fix
--                              attempt). New rows start dirty; existing rows too, so the first
--                              sweep after this migration assesses every open issue.
--   issues.priority_marked_at : when a fact other than an occurrence changed (a verdict, a state, a
--                              triage result, a fix attempt): an assessment that read the facts
--                              before it leaves the issue dirty. Occurrences are told apart by
--                              `occurrence_count`, so the event path writes nothing extra.
--   issues.priority_alerted_at : the rise to urgent went through the alert rules (once; cleared
--                              when the issue is resolved, so a later return can announce again).

ALTER TABLE issues
  ADD COLUMN priority text CHECK (priority IN ('urgent', 'high', 'medium', 'low')),
  ADD COLUMN priority_rank smallint NOT NULL DEFAULT -1 CHECK (priority_rank BETWEEN -1 AND 3),
  ADD COLUMN priority_rule int,
  ADD COLUMN priority_reasons jsonb NOT NULL DEFAULT '[]',
  ADD COLUMN priority_summary text,
  ADD COLUMN priority_facts jsonb NOT NULL DEFAULT '{}',
  ADD COLUMN priority_since timestamptz,
  ADD COLUMN priority_assessed_at timestamptz,
  ADD COLUMN priority_dirty boolean NOT NULL DEFAULT true,
  ADD COLUMN priority_marked_at timestamptz,
  ADD COLUMN priority_alerted_at timestamptz;

-- The default list order: priority, then newest activity (keyset on all three).
CREATE INDEX issues_priority ON issues (tenant_id, project_id, priority_rank DESC, last_seen_at DESC, id DESC) WHERE merged_into IS NULL;
-- What the next assessment has to look at.
CREATE INDEX issues_priority_dirty ON issues (project_id) WHERE priority_dirty AND merged_into IS NULL;

-- One assessment job per project at a time, debounced like a release evaluation
-- (`release_scopes.eval_queued_at`): `queued_at` is set when a job is queued and cleared when it
-- starts, so what changes during a run queues the next one. A timestamp, not a flag: a job that
-- was lost is replaced after a while. `swept_at`: the last assessment of every open issue (the
-- facts that change with time alone: fading, the 7-day window, the newest release).
CREATE TABLE priority_assessments (
  tenant_id    uuid NOT NULL,
  project_id   uuid NOT NULL PRIMARY KEY,
  queued_at    timestamptz,
  ran_at       timestamptz,
  swept_at     timestamptz,
  -- Counts of the last run (issues assessed, changed, alerts): for the API's `assessment` block.
  last_run     jsonb NOT NULL DEFAULT '{}',
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
ALTER TABLE priority_assessments ENABLE ROW LEVEL SECURITY;
ALTER TABLE priority_assessments FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON priority_assessments
  USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()));
GRANT SELECT, INSERT, UPDATE, DELETE ON priority_assessments TO argus_app;

-- Alert rules: only issues at or above this priority (NULL: any), and the trigger `priority`
-- (an issue's rise to urgent).
ALTER TABLE alert_rules ADD COLUMN min_priority text CHECK (min_priority IN ('urgent', 'high', 'medium', 'low'));
ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check CHECK (trigger IN ('new_issue', 'regression', 'monitor', 'dependency', 'priority'));
