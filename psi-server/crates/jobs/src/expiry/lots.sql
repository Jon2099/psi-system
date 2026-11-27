DECLARE expiry_lots NO SCROLL CURSOR FOR
SELECT w.id AS warehouse_id, coalesce(t.destination_warehouse_id,w.id) AS scope_warehouse_id,
       s.id AS sku_id,l.id AS lot_id,l.expires_on,s.warning_days,
       ($2::timestamptz AT TIME ZONE w.timezone)::date AS business_date,
       sum(b.on_hand)::text AS on_hand
FROM stock_balance b
JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id)
JOIN sku s ON (s.org_id,s.id)=(b.org_id,b.sku_id)
JOIN lot l ON (l.org_id,l.id,l.sku_id)=(b.org_id,b.lot_id,b.sku_id)
LEFT JOIN transfer_line t ON (t.org_id,t.transit_warehouse_id)=(w.org_id,w.id)
WHERE b.org_id=$1 AND b.on_hand>0 AND s.expiry_required AND l.expires_on IS NOT NULL
  AND l.expires_on-($2::timestamptz AT TIME ZONE w.timezone)::date<=s.warning_days
GROUP BY w.id,w.timezone,t.destination_warehouse_id,s.id,l.id,l.expires_on,s.warning_days
ORDER BY w.id,l.id
