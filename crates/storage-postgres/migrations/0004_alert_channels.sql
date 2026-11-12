-- Alert channels (P2.5 C3): a rule delivers to a signed generic webhook, a Slack incoming
-- webhook or e-mail. SMTP itself is server configuration (env), never stored per tenant.

ALTER TABLE alert_rules
  ADD COLUMN channel text NOT NULL DEFAULT 'webhook' CHECK (channel IN ('webhook', 'slack', 'email')),
  ADD COLUMN email_to text[],
  -- e-mail rules have no URL; only the generic webhook is signed.
  ALTER COLUMN webhook_url DROP NOT NULL,
  ALTER COLUMN signing_secret DROP NOT NULL;

ALTER TABLE alert_rules ADD CONSTRAINT alert_rules_channel_target CHECK (
  CASE channel
    WHEN 'email' THEN webhook_url IS NULL AND email_to IS NOT NULL AND cardinality(email_to) BETWEEN 1 AND 10
    WHEN 'slack' THEN webhook_url IS NOT NULL AND email_to IS NULL
    ELSE webhook_url IS NOT NULL AND signing_secret IS NOT NULL AND email_to IS NULL
  END);
