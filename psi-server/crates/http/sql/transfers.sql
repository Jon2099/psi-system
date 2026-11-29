WITH visible AS (SELECT warehouse_id FROM warehouse_grant WHERE org_id=$1 AND member_id=$2),
operator AS (SELECT EXISTS(SELECT FROM member_role WHERE org_id=$1 AND member_id=$2 AND role_code='warehouse_operator') AS can_write)
SELECT d.id,jsonb_strip_nulls(jsonb_build_object('kind',d.kind,'doc_no',d.doc_no,'status',d.status,'version',d.version,
    'business_date',d.business_date,'posting_id',p.id,'created_by',d.created_by,
    'coverage',CASE WHEN v.complete THEN 'full' ELSE 'partial' END,
    'progress',CASE WHEN d.status='posted' THEN CASE WHEN v.reversed THEN 'reversed' WHEN v.remaining THEN 'in_transit' ELSE 'completed' END END,
    'allowed_actions',to_jsonb(array_remove(ARRAY[
        CASE WHEN operator.can_write AND d.status='draft' AND v.can_dispatch THEN 'transfer.dispatch' END,
        CASE WHEN operator.can_write AND d.status='draft' AND v.source_visible THEN 'transfer.cancel' END,
        CASE WHEN operator.can_write AND d.status='posted' AND v.can_receive THEN 'transfer.receive' END,
        CASE WHEN operator.can_write AND d.status='posted' AND v.can_receive THEN 'transfer.loss' END,
        CASE WHEN operator.can_write AND d.status='posted' AND v.can_return THEN 'transfer.send_back' END],NULL)))) AS summary
FROM stock_doc d CROSS JOIN operator CROSS JOIN LATERAL (
    SELECT bool_and(src.warehouse_id IS NOT NULL AND dst.warehouse_id IS NOT NULL) AS complete,
        bool_and(src.warehouse_id IS NOT NULL) AS source_visible,
        bool_and(src.warehouse_id IS NOT NULL AND s.enabled AND w.enabled) AS can_dispatch,
        bool_or((src.warehouse_id IS NOT NULL AND ($4::uuid IS NULL OR src.warehouse_id=$4))
            OR (d.status='posted' AND dst.warehouse_id IS NOT NULL AND ($4 IS NULL OR dst.warehouse_id=$4))) AS matches,
        bool_and(rev.doc_id IS NOT NULL) AS reversed,
        bool_or(rev.doc_id IS NULL AND t.dispatched>t.received+t.sent_back+t.lost) AS remaining,
        bool_or(rev.doc_id IS NULL AND t.dispatched>t.received+t.sent_back+t.lost
            AND ((src.warehouse_id IS NOT NULL AND ($4::uuid IS NULL OR src.warehouse_id=$4))
              OR (dst.warehouse_id IS NOT NULL AND ($4 IS NULL OR dst.warehouse_id=$4)))) AS visible_remaining,
        bool_or(dst.warehouse_id IS NOT NULL AND rev.doc_id IS NULL AND w.enabled AND t.dispatched>t.received+t.sent_back+t.lost) AS can_receive,
        bool_or(src.warehouse_id IS NOT NULL AND rev.doc_id IS NULL AND s.enabled AND t.dispatched>t.received+t.sent_back+t.lost) AS can_return
    FROM stock_doc_line l JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,l.id)
    LEFT JOIN reversal_source rev ON (rev.org_id,rev.original_line_id)=(t.org_id,t.dispatch_line_id) AND rev.effective_posting_id IS NOT NULL
    JOIN warehouse s ON (s.org_id,s.id)=(t.org_id,t.source_warehouse_id)
    JOIN warehouse w ON (w.org_id,w.id)=(t.org_id,t.destination_warehouse_id)
    LEFT JOIN visible src ON src.warehouse_id=s.id LEFT JOIN visible dst ON dst.warehouse_id=w.id
    WHERE l.org_id=d.org_id AND l.doc_id=d.id
) v LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
WHERE d.org_id=$1 AND d.kind=$10 AND v.matches AND ($3::text IS NULL OR d.status=$3
    OR (d.status='posted' AND $3=CASE WHEN v.reversed THEN 'reversed' WHEN v.remaining THEN 'in_transit' ELSE 'completed' END))
    AND ($3::text IS DISTINCT FROM 'in_transit' OR v.visible_remaining)
    AND $5::uuid IS NULL AND ($6::uuid IS NULL OR d.id>$6) AND ($7::uuid IS NULL OR d.id=$7) AND ($9::text IS NULL OR d.doc_no=$9)
ORDER BY d.id LIMIT $8
