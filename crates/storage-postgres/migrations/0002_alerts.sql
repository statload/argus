-- Alerting (RFC §19): rules per project, an outbox of deliveries with a dedup key.
-- Nothing is ever sent unless a rule was explicitly configured for the project.

CREATE TABLE alert_rules (
  id             uuid PRIMARY KEY,
  tenant_id      uuid NOT NULL,
  project_id     uuid NOT NULL,
  name           text NOT NULL,
  trigger        text NOT NULL CHECK (trigger IN ('new_issue', 'regression')),
  environment    text,                       -- NULL = any
  min_level      text NOT NULL DEFAULT 'error' CHECK (min_level IN ('debug', 'info', 'warning', 'error', 'fatal')),
  cooldown_secs  int NOT NULL DEFAULT 3600 CHECK (cooldown_secs BETWEEN 60 AND 604800),
  webhook_url    text NOT NULL,              -- secret: may embed a token
  signing_secret text NOT NULL,
  enabled        boolean NOT NULL DEFAULT true,
  created_by     text NOT NULL,
  created_at     timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (tenant_id, project_id) REFERENCES projects (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX alert_rules_project ON alert_rules (project_id) WHERE enabled;

CREATE TABLE alert_deliveries (
  id               uuid PRIMARY KEY,
  tenant_id        uuid NOT NULL,
  project_id       uuid NOT NULL,
  rule_id          uuid NOT NULL REFERENCES alert_rules(id) ON DELETE CASCADE,
  issue_id         uuid NOT NULL,
  trigger          text NOT NULL,
  -- rule + issue + trigger + cooldown window: one incident message, not one per event.
  dedup_key        text NOT NULL,
  state            text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'sent', 'retry', 'dead')),
  attempts         int NOT NULL DEFAULT 0,
  response_status  int,
  last_error       text,
  payload          jsonb NOT NULL,
  created_at       timestamptz NOT NULL DEFAULT now(),
  sent_at          timestamptz,
  UNIQUE (project_id, dedup_key)
);
CREATE INDEX alert_deliveries_rule ON alert_deliveries (rule_id, created_at DESC);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['alert_rules', 'alert_deliveries'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = (SELECT argus_tenant())) WITH CHECK (tenant_id = (SELECT argus_tenant()))', t);
  END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE, DELETE ON alert_rules, alert_deliveries TO argus_app;
