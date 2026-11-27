SELECT e.id, jsonb_strip_nulls(jsonb_build_object(
    'bucket_id',e.bucket_id,'warehouse_id',e.warehouse_id,'sku_id',e.sku_id,'base_unit',s.base_unit,
    'posting_id',e.posting_id,'doc_id',e.doc_id,'doc_no',d.doc_no,'kind',d.kind,'doc_line_id',e.doc_line_id,
    'business_date',d.business_date,'posted_at',e.posted_at,'leg_no',e.leg_no,'quality',e.quality,
    'delta_qty',e.delta_qty::text,'tracking_mode',lot.tracking_mode,
    'lot_id',CASE WHEN lot.tracking_mode='lot' THEN lot.id END,'internal_no',CASE WHEN lot.tracking_mode='lot' THEN lot.internal_no END,
    'serial_id',CASE WHEN lot.tracking_mode='serial' THEN lot.id END,'serial_no',CASE WHEN lot.tracking_mode='serial' THEN lot.internal_no END,
    'return_line_id',ret.doc_line_id,'original_line_id',ret.original_line_id,'receipt_line_id',r.doc_line_id,'purchase_line_id',r.purchase_line_id,'purchase_order_id',o.id,
    'shipment_line_id',ss.doc_line_id,'reservation_id',ss.reservation_id,'sales_line_id',sl.id,'sales_order_id',so.id,
    'customer_id',so.partner_id,'customer_name',so.partner_name,
    'dispatch_line_id',coalesce(t.dispatch_line_id,x.dispatch_line_id),'transfer_action',CASE WHEN t.dispatch_line_id IS NOT NULL THEN 'dispatch' ELSE x.action END,
    'loss_reason_code',l.loss_reason_code,'loss_bucket_id',l.loss_bucket_id,'responsible_member_id',l.responsible_member_id,
    'opening_import_id',l.opening_import_id,'opening_row_id',l.opening_row_id,
    'supplier_id',coalesce(o.partner_id,supplier.id),'supplier_name',coalesce(o.partner_name,supplier.name),
    'delta_value_minor',CASE WHEN m.cost_access THEN e.delta_value::text END,'currency',CASE WHEN m.cost_access THEN 'CNY' END
)) AS item
FROM stock_entry e JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(e.org_id,e.warehouse_id) AND g.member_id=$2
JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
JOIN stock_doc_line l ON (l.org_id,l.id)=(e.org_id,e.doc_line_id)
LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,l.id)
LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
LEFT JOIN inspection_disposition f ON (f.org_id,f.doc_line_id)=(e.org_id,e.doc_line_id)
LEFT JOIN inspection i ON (i.org_id,i.id)=(f.org_id,f.inspection_id)
LEFT JOIN return_source ret ON ret.org_id=e.org_id AND ret.warehouse_id=e.warehouse_id AND ret.doc_line_id=coalesce(i.source_stock_line_id,e.doc_line_id)
LEFT JOIN shipment_source ss ON ss.org_id=e.org_id AND ss.warehouse_id=e.warehouse_id AND ss.doc_line_id=coalesce(ret.original_line_id,i.source_stock_line_id,e.doc_line_id)
LEFT JOIN reservation a ON (a.org_id,a.id)=(ss.org_id,ss.reservation_id)
LEFT JOIN sales_order_line sl ON (sl.org_id,sl.id)=(a.org_id,a.sales_line_id)
LEFT JOIN sales_order so ON (so.org_id,so.id)=(sl.org_id,sl.order_id)
LEFT JOIN opening_import_row src ON (src.org_id,src.import_id,src.id)=(l.org_id,l.opening_import_id,l.opening_row_id)
LEFT JOIN partner supplier ON supplier.org_id=src.org_id AND supplier.id=(src.payload->>'supplier_id')::uuid
JOIN lot ON (lot.org_id,lot.id)=(e.org_id,e.lot_id)
JOIN sku s ON (s.org_id,s.id)=(e.org_id,e.sku_id)
LEFT JOIN receipt_source r ON r.org_id=e.org_id AND r.warehouse_id=e.warehouse_id AND r.doc_line_id=coalesce(ret.original_line_id,i.source_stock_line_id,e.doc_line_id)
LEFT JOIN purchase_order_line ol ON (ol.org_id,ol.id)=(r.org_id,r.purchase_line_id)
LEFT JOIN purchase_order o ON (o.org_id,o.id)=(ol.org_id,ol.order_id)
WHERE e.org_id=$1 AND ($3::uuid IS NULL OR e.warehouse_id=$3) AND ($4::uuid IS NULL OR e.sku_id=$4)
  AND ($5::uuid IS NULL OR (lot.tracking_mode='lot' AND lot.id=$5))
  AND ($6::uuid IS NULL OR (lot.tracking_mode='serial' AND lot.id=$6))
  AND ($7::uuid IS NULL OR e.bucket_id=$7) AND ($8::text IS NULL OR e.quality=$8)
  AND ($9::date IS NULL OR d.business_date<=$9) AND ($10::uuid IS NULL OR e.id>$10)
  AND ($12::uuid IS NULL OR so.partner_id=$12) AND ($13::uuid IS NULL OR so.id=$13)
  AND ($14::uuid IS NULL OR coalesce(o.partner_id,supplier.id)=$14) AND ($15::uuid IS NULL OR o.id=$15)
ORDER BY e.id LIMIT $11
