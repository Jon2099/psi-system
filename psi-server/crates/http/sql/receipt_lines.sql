SELECT jsonb_strip_nulls(jsonb_build_object(
    'line_id', l.id, 'line_no', l.line_no, 'warehouse_id', l.warehouse_id, 'sku_id', l.sku_id,
    'purchase_line_id', r.purchase_line_id, 'sku_description', l.sku_description, 'base_unit', s.base_unit, 'unit_code', l.unit_code,
    'purchase_order_id', order_head.id, 'purchase_order_no', order_head.doc_no,
    'unit_qty', l.unit_qty::text, 'base_qty', l.base_qty::text, 'remaining_return_qty', return_quantity.remaining,
    'tracking_mode', l.tracking_mode,
    'target_quality', l.target_quality, 'quality_reason', l.quality_reason,
    'lot_id', CASE WHEN l.tracking_mode = 'lot' THEN lot.id END,
    'internal_no', CASE WHEN l.tracking_mode = 'lot' THEN lot.internal_no END,
    'lot_version', CASE WHEN l.tracking_mode = 'lot' THEN lot.version END,
    'expiry_required', s.expiry_required, 'date_rule_version', CASE WHEN s.expiry_required THEN s.rule_version END,
    'verified_at', lot.verified_at, 'date_locked_at', lot.date_locked_at,
    'expires_on', lot.expires_on, 'produced_on', lot.produced_on,
    'supplier_lot_no', lot.label_snapshot->>'supplier_lot_no',
    'label_produced_on', lot.label_snapshot->>'produced_on',
    'label_expires_on', lot.label_snapshot->>'expires_on',
    'serial_no', CASE WHEN l.tracking_mode = 'serial' THEN lot.internal_no END,
    'serial_id', CASE WHEN l.tracking_mode = 'serial' THEN lot.id END,
    'cost_minor', CASE WHEN m.cost_access THEN t.cost_minor::text END
))
FROM stock_doc_line l JOIN receipt_source r ON (r.org_id, r.doc_line_id) = (l.org_id, l.id)
JOIN lot ON (lot.org_id, lot.id) = (l.org_id, l.lot_id)
JOIN sku s ON (s.org_id,s.id) = (l.org_id,l.sku_id)
JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
JOIN member m ON (m.org_id,m.id) = (g.org_id,g.member_id)
JOIN purchase_order_line source_line ON (source_line.org_id,source_line.id)=(r.org_id,r.purchase_line_id)
LEFT JOIN purchase_order order_head ON (order_head.org_id,order_head.id)=(source_line.org_id,source_line.order_id)
  AND EXISTS(SELECT FROM member_role WHERE org_id=l.org_id AND member_id=$2
             AND role_code IN ('purchaser','warehouse_operator','warehouse_supervisor'))
LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id) = (l.org_id,l.id)
