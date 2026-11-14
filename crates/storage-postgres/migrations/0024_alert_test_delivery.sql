-- G15: a test message of an alert rule, sent from the dashboard, is an ordinary delivery (same worker path,
-- retries, history) that belongs to no issue. `trigger = 'test'` is the only delivery without one.
ALTER TABLE alert_deliveries ALTER COLUMN issue_id DROP NOT NULL;
ALTER TABLE alert_deliveries ADD CONSTRAINT alert_deliveries_issue_unless_test CHECK (issue_id IS NOT NULL OR trigger = 'test');
