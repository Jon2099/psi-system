ALTER TABLE report_snapshot ADD COLUMN summary jsonb;
CREATE INDEX report_snapshot_expiry ON report_snapshot(expires_at,org_id,id);
CREATE INDEX command_snapshot_owner ON command_result(org_id,actor_ref,resource_id) WHERE command_type='report.inventory';
