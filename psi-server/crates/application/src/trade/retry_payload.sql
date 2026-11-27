SELECT jsonb_strip_nulls(jsonb_build_object(
    'posting_id',t.posting_id,'doc_id',t.doc_id,'trade_type',t.trade_type,'entry_type',t.trade_type,
    'partner_id',t.partner_id,'currency',t.currency,'due_on',coalesce($4,t.due_on),
    'supersedes_version',c.original_version,'supersedes_rejection_id',c.rejected_event_id,
    'hold_id',t.finance_hold_id,'supersedes_posting_id',t.supersedes_posting_id,
    'rejected_event_id',i.event_id,'lines',l.lines))
FROM trade_posting t
LEFT JOIN rejected_trade_correction c ON (c.org_id,c.replacement_doc_id)=(t.org_id,t.doc_id)
JOIN consumer_inbox i ON i.org_id=t.org_id AND i.producer='finance' AND i.event_id=$3
    AND (i.aggregate_id,i.aggregate_version,i.status,i.event_type)=(t.posting_id,t.aggregate_version,'applied','FinanceEntryRejected.v1')
JOIN consumer_inbox_progress progress ON (progress.producer,progress.org_id,progress.aggregate_id,progress.applied_version)=
    (i.producer,i.org_id,i.aggregate_id,i.aggregate_version)
JOIN LATERAL (
    SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object('line_id',l.doc_line_id,'original_line_id',l.original_line_id,
        'order_line_id',coalesce(l.sales_line_id,l.purchase_line_id),'amount_minor',l.amount_minor::text,
        'cost_minor',l.cost_minor::text)) ORDER BY d.line_no) AS lines
    FROM trade_line l JOIN stock_doc_line d ON (d.org_id,d.id)=(l.org_id,l.doc_line_id)
    WHERE (l.org_id,l.posting_id)=(t.org_id,t.posting_id)
    HAVING count(*)>0 AND bool_and(l.finance_entry_id IS NULL)
) l ON true
WHERE t.org_id=$1 AND t.posting_id=$2 AND t.finance_reply_version=t.aggregate_version
    AND NOT EXISTS (SELECT FROM trade_posting newer WHERE newer.org_id=t.org_id AND newer.supersedes_posting_id=t.posting_id)
