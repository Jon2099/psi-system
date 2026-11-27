GRANT USAGE ON SCHEMA public TO __ROLE__;
GRANT SELECT (occurred_at,delivered_at,dead_at) ON outbox TO __ROLE__;
GRANT SELECT (received_at,status) ON consumer_inbox TO __ROLE__;
GRANT SELECT (first_failed_at,status) ON outbox_dead_letter TO __ROLE__;
GRANT SELECT (created_at,status) ON alert_delivery TO __ROLE__;
GRANT SELECT (job_name,next_run_at) ON job_schedule TO __ROLE__;
GRANT SELECT (org_id,warehouse_id,business_date,dirty_since) ON report_dirty TO __ROLE__;
GRANT SELECT (org_id,id,timezone) ON warehouse TO __ROLE__;
GRANT SELECT (requested_at,expires_at,status) ON trace_export TO __ROLE__;
-- Only the row count is exposed by the metrics query.
GRANT SELECT (id) ON trade_receipt_discrepancy TO __ROLE__;
