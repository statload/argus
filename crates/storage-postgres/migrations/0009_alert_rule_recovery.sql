-- Monitor "recovered" notifications (backlog A11): a `monitor` rule can opt in to one message
-- when the scheduled job checks in ok again. Off by default, so existing rules stay silent.

ALTER TABLE alert_rules
  ADD COLUMN notify_recovery boolean NOT NULL DEFAULT false,
  -- only a monitor has a recovery; an issue rule with the flag set would silently never fire
  ADD CONSTRAINT alert_rules_recovery_is_monitor CHECK (NOT notify_recovery OR trigger = 'monitor');
