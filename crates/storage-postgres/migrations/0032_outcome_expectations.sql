-- Outcome expectations (docs/adr/0039): "when X happened, Y must follow within T, with these
-- values". Judged by the worker from the explicit signal (`health` / `argus.outcome`) and from
-- rules over events a project already sends; both produce the same instances.
--
--   outcome_expectations : one row per expectation name of a project — where it comes from (the
--                          SDK, or a rule configured over existing events), the rule itself,
--                          whether it is critical, and what fulfilled it so far (learned: the
--                          job route / span, the platforms), which the "path" of an unmet one
--                          and the lost-telemetry check read.
--   outcome_instances    : one row per (name, environment, key digest): ONE verdict per
--                          expectation however often either side is delivered. The business
--                          key is stored as a keyed digest (never the key, unless the app
--                          opted in, scrubbed); values only as digests. The only table here
--                          that grows with traffic; kept 30 days.
--   outcome_buckets      : release scope (of the expecting side) × name × hour — instances per
--                          verdict, what the release-health signal `outcome_unmet` reads.
--
-- '' stands for "not reported" in environment / platform / release, as in `release_scopes`.

CREATE TABLE outcome_expectations (
  tenant_id       uuid NOT NULL,
  project_id      uuid NOT NULL,
  name            text NOT NULL,
  -- 'sdk': declared by `expect()` in app code; 'rule': configured over existing events.
  source          text NOT NULL CHECK (source IN ('sdk', 'rule')),
  rule            jsonb,
  enabled         boolean NOT NULL DEFAULT true,
  -- The app (or the rule) declared it critical: an unmet one ranks like a broken critical flow.
  critical        boolean NOT NULL DEFAULT false,
  -- Keys of a rule's instances are stored as text too (admin setting; the explicit signal says
  -- it per call with `show_key`).
  store_keys      boolean NOT NULL DEFAULT false,
  -- Learned from fulfilments: {"routes": {"<queue/job | span>": n}, "platforms": {"node": n}}.
  fulfilled_by    jsonb NOT NULL DEFAULT '{}',
  -- Events of this name refused because the key was unusable (missing, rewritten by the scrubber).
  untracked       bigint NOT NULL DEFAULT 0,
  first_seen_at   timestamptz NOT NULL,
  last_seen_at    timestamptz NOT NULL,
  updated_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, name),
  CHECK (source <> 'rule' OR rule IS NOT NULL),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE outcome_instances (
  tenant_id           uuid NOT NULL,
  project_id          uuid NOT NULL,
  name                text NOT NULL,
  environment         text NOT NULL DEFAULT '',
  key_digest          text NOT NULL,
  verdict             text NOT NULL CHECK (verdict IN ('pending', 'orphan', 'met', 'late', 'unmet', 'wrong', 'unknown')),
  -- The first verdict judged (unmet / unknown) and when a later fulfilment revised it.
  first_verdict       text,
  revised_at          timestamptz,
  key_text            text,
  critical            boolean NOT NULL DEFAULT false,
  -- Expecting side (NULL while orphan).
  expected_at         timestamptz,
  within_ms           bigint,
  deadline_at         timestamptz,
  expect_event_id     uuid,
  expect_received_at  timestamptz,
  release             text NOT NULL DEFAULT '',
  platform            text NOT NULL DEFAULT '',
  session_id          uuid,
  subject_id          text,
  trace_id            text,
  operation_id        uuid,
  expect_values       jsonb NOT NULL DEFAULT '{}',
  states              jsonb NOT NULL DEFAULT '[]',
  -- The hour bucket the instance is counted in (the expectation's receive hour).
  bucket_at           timestamptz,
  -- Fulfilling side (the first one applied).
  fulfilled_at        timestamptz,
  fulfil_event_id     uuid,
  fulfil_received_at  timestamptz,
  fulfil_release      text,
  fulfil_platform     text,
  fulfil_route        text,
  fulfil_values       jsonb NOT NULL DEFAULT '{}',
  fulfil_state        text,
  -- check(): mismatched fields, not compared fields, state not allowed.
  result_check        jsonb,
  duplicates          int NOT NULL DEFAULT 0,
  conflicting         int NOT NULL DEFAULT 0,
  judged_at           timestamptz,
  -- Unmet: the path that did happen. Unknown: what could have been lost.
  path                jsonb,
  loss                jsonb,
  issue_id            uuid REFERENCES issues(id) ON DELETE SET NULL,
  created_at          timestamptz NOT NULL DEFAULT now(),
  updated_at          timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, name, environment, key_digest),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
-- The sweeper: pending instances past their deadline.
CREATE INDEX outcome_instances_due ON outcome_instances (tenant_id, deadline_at) WHERE verdict = 'pending';
-- Orphans past their wait.
CREATE INDEX outcome_instances_orphans ON outcome_instances (tenant_id, created_at) WHERE verdict = 'orphan';
-- The outcomes page: recent verdicts of one expectation.
CREATE INDEX outcome_instances_recent ON outcome_instances (tenant_id, project_id, name, expected_at DESC);
CREATE INDEX outcome_instances_issue ON outcome_instances (issue_id) WHERE issue_id IS NOT NULL;
CREATE INDEX outcome_instances_subject ON outcome_instances (tenant_id, project_id, subject_id) WHERE subject_id IS NOT NULL;

CREATE TABLE outcome_buckets (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  environment   text NOT NULL DEFAULT '',
  platform      text NOT NULL DEFAULT '',
  release       text NOT NULL DEFAULT '',
  name          text NOT NULL,
  bucket_at     timestamptz NOT NULL,
  expected      bigint NOT NULL DEFAULT 0,
  met           bigint NOT NULL DEFAULT 0,
  late          bigint NOT NULL DEFAULT 0,
  unmet         bigint NOT NULL DEFAULT 0,
  wrong         bigint NOT NULL DEFAULT 0,
  unknown       bigint NOT NULL DEFAULT 0,
  -- Repeated deliveries of either side (counted, never a second verdict).
  duplicates    bigint NOT NULL DEFAULT 0,
  -- Fulfilment delay of met + late instances (ms).
  fulfil_ms_sum double precision NOT NULL DEFAULT 0,
  fulfil_ms_max double precision NOT NULL DEFAULT 0,
  PRIMARY KEY (project_id, environment, platform, release, name, bucket_at),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX outcome_buckets_name ON outcome_buckets (tenant_id, project_id, name, bucket_at);

-- The ONE issue of an expectation and failure mode in an environment (not per key): every
-- unmet / wrong instance is an occurrence of it (`issue_occurrences`, the expecting event).
CREATE TABLE outcome_issues (
  tenant_id     uuid NOT NULL,
  project_id    uuid NOT NULL,
  environment   text NOT NULL DEFAULT '',
  name          text NOT NULL,
  mode          text NOT NULL CHECK (mode IN ('unmet', 'wrong')),
  issue_id      uuid NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
  -- When the last failure was announced with the `outcome` trigger (one per incident, below).
  alerted_at    timestamptz,
  created_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (project_id, environment, name, mode),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX outcome_issues_issue ON outcome_issues (issue_id);

-- The `outcome` alert trigger: the first failure of an incident of an expectation.
ALTER TABLE alert_rules DROP CONSTRAINT alert_rules_trigger_check;
ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_trigger_check CHECK (trigger IN ('new_issue', 'regression', 'monitor', 'dependency', 'priority', 'outcome'));

-- One sweeper job per tenant (the `sweep_flows` pattern).
CREATE UNIQUE INDEX jobs_outcome_sweeper ON jobs (tenant_id) WHERE kind = 'sweep_outcomes' AND state <> 'dead';

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['outcome_expectations', 'outcome_instances', 'outcome_buckets', 'outcome_issues'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO argus_app', t);
  END LOOP;
END $$;
