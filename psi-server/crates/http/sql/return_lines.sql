SELECT jsonb_strip_nulls(jsonb_build_object(
    'line_id',l.id,'line_no',l.line_no,'warehouse_id',l.warehouse_id,'sku_id',l.sku_id,'sku_description',l.sku_description,
    'original_line_id',r.original_line_id,'original_doc_id',orig.doc_id,'original_doc_no',original_doc.doc_no,
    'original_posting_id',orig.posting_id,
    'sales_line_id',orig.sales_line_id,'purchase_line_id',orig.purchase_line_id,'bucket_id',r.bucket_id,
    'quality',coalesce(b.quality,l.target_quality),'quality_reason',l.quality_reason,'tracking_mode',l.tracking_mode,
    'base_unit',s.base_unit,'unit_code',l.unit_code,'unit_qty',l.unit_qty::text,'base_qty',l.base_qty::text,
    'lot_id',CASE WHEN l.tracking_mode='lot' THEN lot.id END,'internal_no',CASE WHEN l.tracking_mode='lot' THEN lot.internal_no END,
    'serial_id',CASE WHEN l.tracking_mode='serial' THEN lot.id END,'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,
    'amount_minor',t.amount_minor::text,'cost_minor',CASE WHEN m.cost_access THEN t.cost_minor::text END,
    'variance_minor',CASE WHEN m.cost_access AND orig.purchase_line_id IS NOT NULL THEN (t.amount_minor-t.cost_minor)::text END
))
FROM stock_doc_line l JOIN return_source r ON (r.org_id,r.doc_line_id)=(l.org_id,l.id)
JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id)
JOIN trade_line orig ON (orig.org_id,orig.doc_line_id)=(r.org_id,r.original_line_id)
LEFT JOIN stock_doc original_doc ON (original_doc.org_id,original_doc.id)=(orig.org_id,orig.doc_id)
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(l.org_id,l.warehouse_id) AND g.member_id=$2
JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
LEFT JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id)
LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
WHERE l.org_id=$1 AND l.doc_id=$3 ORDER BY l.line_no
