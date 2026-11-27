WITH links AS (
    SELECT c.original_posting_id,n.posting_id AS replacement
    FROM rejected_trade_correction c JOIN trade_posting n ON (n.org_id,n.doc_id)=(c.org_id,c.replacement_doc_id)
    WHERE c.org_id=$1 AND (c.original_posting_id=$3 OR n.posting_id=$3)
      AND NOT EXISTS(SELECT FROM unnest(c.warehouses) w(id) WHERE NOT EXISTS(SELECT FROM warehouse_grant g
        WHERE (g.org_id,g.member_id,g.warehouse_id)=(c.org_id,$2,w.id)))
)
SELECT jsonb_strip_nulls(jsonb_build_object('posting_id',t.posting_id,'doc_id',t.doc_id,'trade_type',t.trade_type,
    'aggregate_version',t.aggregate_version,'event_id',t.current_event_id,'finance_status',t.finance_status,
    'finance_reply_version',t.finance_reply_version,'finance_reply_event_id',t.finance_reply_event_id,
    'supersedes_posting_id',(SELECT original_posting_id FROM links WHERE replacement=t.posting_id),
    'superseded_by_posting_id',(SELECT replacement FROM links WHERE original_posting_id=t.posting_id),'finance_error',t.finance_error,'due_on',t.due_on,
    'allowed_actions',CASE WHEN t.finance_status='needs_review' AND visible.active AND EXISTS (
        SELECT FROM member_role m WHERE (m.org_id,m.member_id,m.role_code)=(t.org_id,$2,'warehouse_operator'))
        AND NOT EXISTS(SELECT FROM trade_posting newer WHERE newer.org_id=t.org_id AND newer.supersedes_posting_id=t.posting_id)
        THEN CASE WHEN t.trade_type IN ('receipt','shipment','sales_return','purchase_return') THEN ARRAY['trade.retry','trade.replace'] ELSE ARRAY['trade.retry'] END ELSE ARRAY[]::text[] END))
FROM trade_posting t JOIN LATERAL (
    SELECT bool_and(w.enabled) AS active FROM stock_doc_line l
    JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,l.warehouse_id)
    LEFT JOIN warehouse_grant g ON (g.org_id,g.warehouse_id,g.member_id)=(l.org_id,l.warehouse_id,$2)
    WHERE (l.org_id,l.doc_id)=(t.org_id,t.doc_id) HAVING count(*)>0 AND bool_and(g.member_id IS NOT NULL)
) visible ON true
WHERE t.org_id=$1 AND t.posting_id=$3
