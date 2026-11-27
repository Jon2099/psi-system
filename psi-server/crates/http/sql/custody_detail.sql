SELECT jsonb_strip_nulls(jsonb_build_object(
    'id',u.id,'warehouse_id',u.warehouse_id,'custody_tag',u.custody_tag,'description',u.description,'unit_code',u.unit_code,
    'quantity',u.quantity::text,'evidence_ref',u.evidence_ref,'received_by',u.received_by,'received_at',u.received_at,'version',u.version,
    'status',CASE WHEN u.claimed_line_id IS NULL THEN 'unclaimed' ELSE 'claimed' END,
    'claimed_line_id',v.doc_line_id,'original_line_id',v.original_line_id,'return_id',v.doc_id,'posting_id',v.posting_id,
    'allowed_actions',CASE WHEN u.claimed_line_id IS NULL AND w.enabled AND EXISTS(
        SELECT FROM member_role WHERE org_id=u.org_id AND member_id=$2 AND role_code='warehouse_operator')
        THEN '["unidentified_return.claim"]'::jsonb ELSE '[]'::jsonb END
))
FROM unidentified_return u
JOIN warehouse w ON (w.org_id,w.id)=(u.org_id,u.warehouse_id)
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(u.org_id,u.warehouse_id) AND g.member_id=$2
LEFT JOIN LATERAL (
    SELECT t.doc_line_id,t.original_line_id,t.doc_id,t.posting_id FROM trade_line t
    JOIN return_source r ON (r.org_id,r.doc_line_id)=(t.org_id,t.doc_line_id)
    JOIN warehouse_grant granted ON (granted.org_id,granted.warehouse_id)=(r.org_id,r.warehouse_id) AND granted.member_id=$2
    WHERE t.org_id=u.org_id AND t.doc_line_id=u.claimed_line_id
) v ON true
WHERE u.org_id=$1 AND u.id=$3
