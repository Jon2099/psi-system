SELECT jsonb_build_object(
    'line_id', l.id, 'line_no', l.line_no, 'sku_id', l.sku_id, 'warehouse_id', l.warehouse_id,
    'sku_description', l.sku_description, 'unit_code', l.unit_code, 'unit_qty', l.unit_qty::text,
    'base_per_unit', l.base_per_unit::text, 'ordered', l.ordered::text, 'shipped', l.shipped::text,
    'delivery_on',l.delivery_on,'min_remaining_days',l.min_remaining_days,
    'reserved',coalesce(a.net,0)::qty::text,'reservations',coalesce(a.items,'[]'::jsonb),
    'closed', l.closed::text, 'returned', COALESCE(returns.quantity, 0)::text,
    'net_price_per_base', l.net_price_per_base::text, 'net_minor', l.net_minor::text
)
FROM sales_order_line l
JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
LEFT JOIN LATERAL (
    SELECT sum(r.allocated-r.shipped-r.released) AS net,
           jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
              'reservation_id',r.id,'bucket_id',r.bucket_id,'version',r.version,'state',r.state,'expires_at',r.expires_at,
              'remaining',(r.allocated-r.released-r.shipped)::qty::text,'tracking_mode',lot.tracking_mode,
              'lot_id',CASE WHEN lot.tracking_mode='lot' THEN lot.id END,
              'internal_no',CASE WHEN lot.tracking_mode='lot' THEN lot.internal_no END,'expires_on',lot.expires_on,
              'serial_id',CASE WHEN lot.tracking_mode='serial' THEN lot.id END,
              'serial_no',CASE WHEN lot.tracking_mode='serial' THEN lot.internal_no END)) ORDER BY r.id) AS items
    FROM reservation r JOIN lot ON (lot.org_id,lot.id)=(r.org_id,r.lot_id)
    WHERE r.org_id=l.org_id AND r.sales_line_id=l.id AND r.state IN ('active','pending_realloc')
) a ON true
LEFT JOIN LATERAL (
    SELECT sum(ret.base_qty) AS quantity
    FROM reservation r JOIN shipment_source receipt ON (receipt.org_id,receipt.reservation_id)=(r.org_id,r.id)
    JOIN return_source src ON (src.org_id, src.original_line_id) = (receipt.org_id, receipt.doc_line_id)
    JOIN stock_doc_line ret ON (ret.org_id, ret.id) = (src.org_id, src.doc_line_id)
    JOIN posting posted ON (posted.org_id, posted.doc_id) = (ret.org_id, ret.doc_id)
    WHERE receipt.org_id = l.org_id AND r.sales_line_id = l.id
      AND NOT EXISTS (
          SELECT FROM reversal_source r WHERE r.org_id = ret.org_id
            AND r.original_line_id = ret.id AND r.effective_posting_id IS NOT NULL
      )
) returns ON true
WHERE l.org_id = $1 AND l.order_id = $3
ORDER BY l.line_no
