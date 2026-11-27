SELECT jsonb_strip_nulls(jsonb_build_object('line_id',l.id,'line_no',l.line_no,'warehouse_id',scope.warehouse_id,'dispatch_line_id',scope.dispatch_line_id,'sku_id',l.sku_id,
    'sku_description',l.sku_description,'unit_code',l.unit_code,'unit_qty',l.unit_qty::text,'base_qty',l.base_qty::text,'tracking_mode',l.tracking_mode,
    'lot_id',CASE WHEN l.tracking_mode='lot' THEN l.lot_id END,'internal_no',CASE WHEN l.tracking_mode='lot' THEN lot.internal_no END,
    'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,'serial_id',CASE WHEN l.tracking_mode='serial' THEN l.lot_id END,
    'loss_bucket_id',l.loss_bucket_id,'quality',b.quality,'loss_reason_code',l.loss_reason_code,'reason',l.reason,
    'evidence_ref',l.evidence_ref,'responsible_member_id',l.responsible_member_id,'entry_id',e.id,'cost_minor',CASE WHEN m.cost_access THEN (-e.delta_value)::text END))
FROM stock_doc_line l JOIN loss_line_scope scope ON (scope.org_id,scope.line_id)=(l.org_id,l.id) JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(scope.org_id,scope.warehouse_id) AND g.member_id=$2
JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id)
LEFT JOIN stock_balance b ON (b.org_id,b.id)=(l.org_id,l.loss_bucket_id)
LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(l.org_id,l.id) AND e.leg_no=1
WHERE l.org_id=$1 AND l.doc_id=$3 ORDER BY l.line_no
