WITH due AS (
    SELECT t.org_id,t.posting_id,t.aggregate_version,t.current_event_id
    FROM trade_posting t JOIN outbox o ON (o.org_id,o.event_id)=(t.org_id,t.current_event_id)
    LEFT JOIN trade_receipt_check c ON (c.org_id,c.posting_id,c.aggregate_version)=(t.org_id,t.posting_id,t.aggregate_version)
    WHERE t.finance_status='pending' AND o.delivered_at < now()-interval '5 minutes'
        AND (c.next_check_at IS NULL OR c.next_check_at<=now())
    ORDER BY c.next_check_at NULLS FIRST,o.delivered_at,t.org_id,t.posting_id
    LIMIT 1 FOR UPDATE OF t SKIP LOCKED
)
INSERT INTO trade_receipt_check(org_id,posting_id,aggregate_version,event_id,attempt_id,next_check_at)
SELECT org_id,posting_id,aggregate_version,current_event_id,$1,clock_timestamp()+interval '1 minute' FROM due
ON CONFLICT (org_id,posting_id,aggregate_version) DO UPDATE SET attempt_id=excluded.attempt_id,next_check_at=excluded.next_check_at
    WHERE trade_receipt_check.next_check_at<=now()
RETURNING org_id,posting_id,aggregate_version,event_id
