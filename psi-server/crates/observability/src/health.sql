WITH queue(queue, depth, oldest) AS (
    SELECT 'outbox',count(*),min(occurred_at) FROM outbox WHERE delivered_at IS NULL AND dead_at IS NULL
    UNION ALL SELECT 'inbox',count(*),min(received_at) FROM consumer_inbox WHERE status='pending'
    UNION ALL SELECT 'outbox_dead',count(*),min(first_failed_at) FROM outbox_dead_letter WHERE status='pending'
    UNION ALL SELECT 'inbox_dead',count(*),min(received_at) FROM consumer_inbox WHERE status='dead'
    UNION ALL SELECT 'notification',count(*),min(created_at) FROM alert_delivery WHERE status IN ('pending','sending','failed')
    UNION ALL SELECT 'notification_review',count(*),min(created_at) FROM alert_delivery WHERE status='review'
    UNION ALL SELECT 'expiry_overdue',count(*),min(next_run_at) FROM job_schedule WHERE job_name='expiry_scan' AND next_run_at<now()
    UNION ALL SELECT 'inventory_projection',count(*),min(r.dirty_since) FROM report_dirty r
        JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id)
        WHERE r.business_date<(now() AT TIME ZONE w.timezone)::date
    UNION ALL SELECT 'trace_export',count(*),min(requested_at) FROM trace_export
        WHERE status IN ('queued','running') AND expires_at>now()
), sessions AS (
    SELECT count(*) FILTER (WHERE state IS NOT NULL) AS visible, count(*) AS total,
           count(*) FILTER (WHERE wait_event_type='Lock') AS waiting
    FROM pg_stat_activity WHERE datname=current_database() AND application_name IN ('psi-api','psi-worker')
)
SELECT 'psi_db_queue_items' AS metric,queue AS label,depth::text AS value FROM queue
UNION ALL SELECT 'psi_db_queue_oldest_age_seconds',queue,greatest(0,extract(epoch FROM now()-oldest))::text FROM queue
UNION ALL SELECT 'psi_db_transaction_commits_total',NULL,xact_commit::text FROM pg_stat_database WHERE datname=current_database()
UNION ALL SELECT 'psi_db_transaction_rollbacks_total',NULL,xact_rollback::text FROM pg_stat_database WHERE datname=current_database()
UNION ALL SELECT 'psi_db_deadlocks_total',NULL,deadlocks::text FROM pg_stat_database WHERE datname=current_database()
UNION ALL SELECT 'psi_db_psi_sessions',NULL,total::text FROM sessions
UNION ALL SELECT 'psi_db_visible_psi_sessions',NULL,visible::text FROM sessions
UNION ALL SELECT 'psi_db_psi_lock_waiters',NULL,waiting::text FROM sessions
UNION ALL SELECT 'psi_db_receipt_discrepancies_total',NULL,count(*)::text FROM trade_receipt_discrepancy
UNION ALL SELECT 'psi_db_audit_months_missing',NULL,count(*)::text
FROM generate_series(0,3) n
WHERE NOT EXISTS (SELECT FROM pg_inherits WHERE inhparent='public.audit_event'::regclass
    AND inhrelid=to_regclass('public.audit_event_'||to_char((now() AT TIME ZONE 'UTC')+n*interval '1 month','YYYY_MM'))
    AND NOT inhdetachpending)
