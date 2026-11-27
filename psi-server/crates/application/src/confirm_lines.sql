SELECT l.id, s.enabled, s.name || ' ' || s.specification AS description,
       u.base_per_unit::text AS ratio,
       (round(l.ordered, s.qty_scale) = l.ordered
        AND CASE u.measure_mode
            WHEN 'fixed' THEN round(l.unit_qty * u.base_per_unit, s.qty_scale) = l.ordered
            WHEN 'weighed' THEN s.tracking_mode <> 'serial'
            ELSE false
        END) AS valid_conversion
FROM purchase_order_line l
JOIN sku s ON (s.org_id, s.id) = (l.org_id, l.sku_id)
JOIN sku_unit u ON (u.org_id, u.sku_id, u.unit_code) = (l.org_id, l.sku_id, l.unit_code)
WHERE l.org_id = $1 AND l.order_id = $2
ORDER BY l.sku_id, l.unit_code, l.id
FOR SHARE OF s, u
