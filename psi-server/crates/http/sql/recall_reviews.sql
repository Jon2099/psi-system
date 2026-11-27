SELECT r.id,jsonb_strip_nulls(jsonb_build_object('case_id',r.case_id,'kind',r.kind,'lot_id',r.lot_id,'status',r.status,
    'requested_by',r.requested_by,'requested_at',r.requested_at,'decided_by',r.decided_by,'decided_at',r.decided_at,
    'reason',r.reason,'evidence_ref',r.evidence_ref,'decision_reason',r.decision_reason,'case_version',c.version,
    'snapshot',CASE WHEN $4::uuid IS NOT NULL THEN r.snapshot END,
    'allowed_actions',CASE WHEN r.status<>'pending' THEN '[]'::jsonb
        WHEN r.requested_by=$2 THEN '["withdraw"]'::jsonb WHEN EXISTS (
            SELECT FROM member_role m WHERE m.org_id=r.org_id AND m.member_id=$2 AND m.role_code='quality_supervisor')
        THEN '["approve","reject"]'::jsonb ELSE '[]'::jsonb END)) AS detail
FROM recall_review r JOIN recall_case c ON (c.org_id,c.id)=(r.org_id,r.case_id)
WHERE r.org_id=$1 AND r.case_id=$3 AND ($4 IS NULL OR r.id=$4) AND ($5::uuid IS NULL OR r.id>$5)
  AND NOT EXISTS (SELECT FROM (
        SELECT unnest(r.warehouse_ids) AS warehouse_id UNION
        SELECT w.warehouse_id FROM recall_lot rl JOIN lot_business_warehouse w ON (w.org_id,w.lot_id)=(rl.org_id,rl.lot_id)
        WHERE rl.org_id=r.org_id AND rl.case_id=r.case_id AND (r.lot_id IS NULL OR rl.lot_id=r.lot_id)
    ) scope WHERE NOT EXISTS (SELECT FROM warehouse_grant g WHERE g.org_id=r.org_id AND g.member_id=$2 AND g.warehouse_id=scope.warehouse_id))
ORDER BY r.id LIMIT $6
