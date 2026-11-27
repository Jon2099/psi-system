SELECT r.state IN ('active','consumed') AND r.expires_at>$3 AND lot.recall_status='clear'
    AND s.enabled AND w.enabled AND l.closed=0 AND (NOT s.expiry_required OR (lot.verified_at IS NOT NULL AND lot.expires_on IS NOT NULL
         AND lot.expires_on-greatest(l.delivery_on,($3::timestamptz AT TIME ZONE w.timezone)::date)>=greatest(l.min_remaining_days,s.min_ship_days)))
    AND NOT EXISTS (SELECT FROM reservation next WHERE (next.org_id,next.sales_line_id,next.bucket_id)=(r.org_id,r.sales_line_id,r.bucket_id)
        AND next.id<>r.id AND next.state IN ('active','pending_realloc')), r.bucket_id
FROM reservation r JOIN lot ON (lot.org_id,lot.id)=(r.org_id,r.lot_id)
JOIN sku s ON (s.org_id,s.id)=(r.org_id,r.sku_id)
JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id)
JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id)
WHERE r.org_id=$1 AND r.id=$2
