SELECT b.id, jsonb_strip_nulls(jsonb_build_object(
    'bucket_id',b.id,'warehouse_id',b.warehouse_id,'sku_id',b.sku_id,'sku_code',s.code,'sku_name',s.name,'base_unit',s.base_unit,
    'tracking_mode',b.tracking_mode,'quality',b.quality,'on_hand',b.on_hand::text,'reserved',b.reserved::text,
    'available_qty',(CASE WHEN w.enabled AND w.kind='saleable' AND s.enabled AND b.quality='qualified'
        AND lot.recall_status='clear' AND NOT state.frozen AND (NOT s.expiry_required OR
        (lot.verified_at IS NOT NULL AND lot.expires_on-state.today>=s.min_ship_days))
        THEN b.on_hand-b.reserved ELSE 0 END)::qty::text,
    'frozen',state.frozen,'lot_id',CASE WHEN b.tracking_mode='lot' THEN lot.id END,
    'internal_no',CASE WHEN b.tracking_mode='lot' THEN lot.internal_no END,
    'serial_id',CASE WHEN b.tracking_mode='serial' THEN lot.id END,
    'serial_no',CASE WHEN b.tracking_mode='serial' THEN lot.internal_no END,
    'recall_status',CASE WHEN b.tracking_mode='lot' THEN lot.recall_status END,
    'expires_on',lot.expires_on,'remaining_days',lot.expires_on-state.today,'date_verified_at',lot.verified_at,
    'value_minor',CASE WHEN m.cost_access THEN b.value::text END,'currency',CASE WHEN m.cost_access THEN 'CNY' END
)) AS item
FROM stock_balance b JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id)
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.id) AND g.member_id=$2
JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
JOIN sku s ON (s.org_id,s.id)=(b.org_id,b.sku_id)
JOIN lot ON (lot.org_id,lot.id)=(b.org_id,b.lot_id)
CROSS JOIN LATERAL (SELECT (now() AT TIME ZONE w.timezone)::date AS today, EXISTS(
    SELECT FROM count_scope c WHERE c.org_id=b.org_id AND c.warehouse_id=b.warehouse_id AND c.sku_id=b.sku_id AND c.state='frozen'
) AS frozen) state
WHERE b.org_id=$1 AND ($3::uuid IS NULL OR w.id=$3) AND ($4::uuid IS NULL OR s.id=$4)
  AND ($5::uuid IS NULL OR (b.tracking_mode='lot' AND lot.id=$5))
  AND ($6::uuid IS NULL OR (b.tracking_mode='serial' AND lot.id=$6))
  AND ($7::uuid IS NULL OR b.id=$7) AND ($8::text IS NULL OR b.quality=$8)
  AND ($9::date IS NULL OR lot.expires_on<=$9)
  AND ($10::uuid IS NULL OR b.id>$10)
  AND (NOT $12 OR (s.expiry_required AND b.on_hand>0 AND lot.expires_on<=coalesce($9,state.today+s.warning_days)))
ORDER BY b.id LIMIT $11
