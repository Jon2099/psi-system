WITH decision AS (
    SELECT s.expiry_required,
           CASE WHEN w.kind = 'quarantine' THEN 'quarantine_warehouse'
                WHEN l.recall_status = 'blocked' THEN 'lot_recalled'
                WHEN s.inspection_required THEN 'inspection_required'
                WHEN s.expiry_required AND l.verified_at IS NULL THEN 'dates_unverified'
                WHEN s.expiry_required AND l.expires_on - greatest(
                    ($5::timestamptz AT TIME ZONE w.timezone)::date,
                    ($6::timestamptz AT TIME ZONE w.timezone)::date
                ) < s.min_receipt_days THEN 'insufficient_shelf_life'
                ELSE 'accepted'
           END AS reason
    FROM sku s JOIN lot l ON (l.org_id, l.sku_id) = (s.org_id, s.id)
    JOIN warehouse w ON w.org_id = s.org_id
    WHERE s.org_id = $1 AND s.id = $2 AND l.id = $3 AND w.id = $4
)
SELECT CASE WHEN reason IN ('quarantine_warehouse', 'lot_recalled') THEN 'quarantined'
            WHEN reason = 'accepted' THEN 'qualified' ELSE 'pending' END,
       reason, expiry_required AND reason = 'accepted'
FROM decision
