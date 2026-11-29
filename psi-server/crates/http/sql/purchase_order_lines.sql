SELECT jsonb_build_object(
    'line_id', l.id, 'line_no', l.line_no, 'sku_id', l.sku_id, 'warehouse_id', l.warehouse_id,
    'sku_description', l.sku_description, 'base_unit', s.base_unit, 'unit_code', l.unit_code, 'unit_qty', l.unit_qty::text,
    'base_per_unit', l.base_per_unit::text, 'ordered', l.ordered::text, 'received', l.received::text,
    'closed', l.closed::text, 'returned', COALESCE(returns.quantity, 0)::text,
    'net_price_per_base', l.net_price_per_base::text, 'net_minor', l.net_minor::text
)
FROM purchase_order_line l
JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
JOIN sku s ON (s.org_id, s.id) = (l.org_id, l.sku_id)
LEFT JOIN LATERAL (
    SELECT sum(ret.base_qty) AS quantity
    FROM receipt_source receipt
    JOIN return_source src ON (src.org_id, src.original_line_id) = (receipt.org_id, receipt.doc_line_id)
    JOIN stock_doc_line ret ON (ret.org_id, ret.id) = (src.org_id, src.doc_line_id)
    JOIN posting posted ON (posted.org_id, posted.doc_id) = (ret.org_id, ret.doc_id)
    WHERE receipt.org_id = l.org_id AND receipt.purchase_line_id = l.id
      AND NOT EXISTS (
          SELECT FROM reversal_source r WHERE r.org_id = ret.org_id
            AND r.original_line_id = ret.id AND r.effective_posting_id IS NOT NULL
      )
) returns ON true
WHERE l.org_id = $1 AND l.order_id = $3
ORDER BY l.line_no
