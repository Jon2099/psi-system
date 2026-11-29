SELECT jsonb_strip_nulls(jsonb_build_object('lot_id',CASE WHEN $5='lot' THEN l.id END,'sku_id',l.sku_id,'internal_no',CASE WHEN $5='lot' THEN l.internal_no END,
    'serial_id',CASE WHEN $5='serial' THEN l.id END,'serial_no',CASE WHEN $5='serial' THEN l.internal_no END,
    'sku_name',s.name,'base_unit',s.base_unit,'producer_id',l.producer_id,'supplier_lot_no',l.supplier_lot_no,
    'recall_status',CASE WHEN $5='lot' THEN l.recall_status END,'produced_on',l.produced_on,'expires_on',l.expires_on,
    'date_verified_at',l.verified_at))
FROM lot l JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
WHERE l.org_id=$1 AND l.id=$3 AND l.tracking_mode=$5 AND EXISTS (
    SELECT FROM lot_business_warehouse w JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id)
    WHERE w.org_id=l.org_id AND w.lot_id=l.id AND g.member_id=$2 AND ($4::uuid[] IS NULL OR w.warehouse_id=ANY($4))
)
