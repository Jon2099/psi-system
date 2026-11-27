SELECT jsonb_strip_nulls(jsonb_build_object(
    'line_id', l.id, 'line_no', l.line_no, 'warehouse_id', l.warehouse_id, 'sku_id', l.sku_id,
    'sales_line_id', a.sales_line_id,'reservation_id',r.reservation_id,'bucket_id',a.bucket_id,'order_id',ol.order_id, 'sku_description', l.sku_description, 'unit_code', l.unit_code,
    'unit_qty', l.unit_qty::text, 'base_qty', l.base_qty::text, 'tracking_mode', l.tracking_mode,
    'quality',b.quality,'base_unit',s.base_unit,'base_per_unit',l.base_per_unit::text,
    'amount_minor',t.amount_minor::text,'currency','CNY',
    'lot_id', CASE WHEN l.tracking_mode = 'lot' THEN lot.id END,
    'internal_no', CASE WHEN l.tracking_mode = 'lot' THEN lot.internal_no END,
    'lot_version', CASE WHEN l.tracking_mode = 'lot' THEN lot.version END,
    'date_rule_version', CASE WHEN s.expiry_required THEN s.rule_version END,
    'verified_at', lot.verified_at, 'date_locked_at', lot.date_locked_at,
    'expires_on', lot.expires_on, 'produced_on', lot.produced_on,
    'serial_no', CASE WHEN l.tracking_mode = 'serial' THEN lot.internal_no END,
    'serial_id', CASE WHEN l.tracking_mode = 'serial' THEN lot.id END,
    'cost_minor', CASE WHEN m.cost_access THEN t.cost_minor::text END
))
FROM stock_doc_line l JOIN shipment_source r ON (r.org_id, r.doc_line_id) = (l.org_id, l.id)
JOIN reservation a ON (a.org_id,a.id)=(r.org_id,r.reservation_id)
JOIN stock_balance b ON (b.org_id,b.id)=(a.org_id,a.bucket_id)
JOIN sales_order_line ol ON (ol.org_id,ol.id)=(a.org_id,a.sales_line_id)
JOIN lot ON (lot.org_id, lot.id) = (l.org_id, l.lot_id)
JOIN sku s ON (s.org_id,s.id) = (l.org_id,l.sku_id)
JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
JOIN member m ON (m.org_id,m.id) = (g.org_id,g.member_id)
LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id) = (l.org_id,l.id)
WHERE l.org_id = $1 AND l.doc_id = $3
ORDER BY l.line_no
