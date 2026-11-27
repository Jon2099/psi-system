SELECT jsonb_strip_nulls(jsonb_build_object('line_id',l.id,'line_no',l.line_no,'version',t.version,
    'source_warehouse_id',src.warehouse_id,'destination_warehouse_id',dst.warehouse_id,
    'source_bucket_id',CASE WHEN src.warehouse_id IS NOT NULL THEN t.planned_bucket_id END,
    'sku_id',l.sku_id,'sku_description',l.sku_description,'base_unit',l.unit_code,'base_qty',l.base_qty::text,
    'tracking_mode',l.tracking_mode,'lot_id',CASE WHEN l.tracking_mode='lot' THEN l.lot_id END,
    'internal_no',CASE WHEN l.tracking_mode='lot' THEN lot.internal_no END,'serial_id',CASE WHEN l.tracking_mode='serial' THEN l.lot_id END,
    'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,'quality',b.quality,
    'reversed',rev.doc_id IS NOT NULL,'dispatched_qty',CASE WHEN p.id IS NOT NULL THEN t.dispatched::text END,'received_qty',t.received::text,
    'sent_back_qty',t.sent_back::text,'lost_qty',t.lost::text,'remaining_qty',CASE WHEN rev.doc_id IS NOT NULL THEN 0::qty::text WHEN p.id IS NOT NULL THEN (t.dispatched-t.received-t.sent_back-t.lost)::qty::text END,
    'dispatched_value_minor',CASE WHEN m.cost_access THEN e.delta_value::text END,'in_transit_value_minor',CASE WHEN m.cost_access THEN b.value::text END,
    'legs',coalesce((SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object('action',x.action,'doc_id',z.doc_id,'line_id',z.id,
        'status',h.status,'reversed',undo.doc_id IS NOT NULL,'business_date',h.business_date,'base_qty',z.base_qty::text,'quality',z.target_quality,
        'value_minor',CASE WHEN m.cost_access THEN (-debit.delta_value)::text END)) ORDER BY z.id)
        FROM transfer_leg x JOIN stock_doc_line z ON (z.org_id,z.id)=(x.org_id,x.doc_line_id)
        JOIN stock_doc h ON (h.org_id,h.id)=(z.org_id,z.doc_id)
        LEFT JOIN reversal_source undo ON (undo.org_id,undo.original_line_id)=(z.org_id,z.id) AND undo.effective_posting_id IS NOT NULL
        LEFT JOIN stock_entry debit ON (debit.org_id,debit.doc_line_id)=(z.org_id,z.id) AND debit.leg_no=1
        WHERE (x.org_id,x.dispatch_line_id)=(t.org_id,t.dispatch_line_id) AND (h.status='posted' OR dst.warehouse_id IS NOT NULL)),'[]'::jsonb)))
FROM stock_doc_line l JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,l.id)
LEFT JOIN reversal_source rev ON (rev.org_id,rev.original_line_id)=(t.org_id,t.dispatch_line_id) AND rev.effective_posting_id IS NOT NULL
JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id)
LEFT JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(l.org_id,l.id) AND e.leg_no=2
LEFT JOIN stock_balance b ON (b.org_id,b.id)=(e.org_id,e.bucket_id)
JOIN member m ON m.org_id=t.org_id AND m.id=$2
LEFT JOIN warehouse_grant src ON (src.org_id,src.warehouse_id)=(t.org_id,t.source_warehouse_id) AND src.member_id=$2
LEFT JOIN warehouse_grant dst ON (dst.org_id,dst.warehouse_id)=(t.org_id,t.destination_warehouse_id) AND dst.member_id=$2
WHERE l.org_id=$1 AND l.doc_id=$3 AND (src.member_id IS NOT NULL OR (p.id IS NOT NULL AND dst.member_id IS NOT NULL))
ORDER BY l.line_no
