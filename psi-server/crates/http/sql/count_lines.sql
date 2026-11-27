WITH access AS (
    SELECT d.status IN ('posted','completed_no_adjustment','cancelled') OR (
        d.status IN ('submitted','approved') AND d.created_by<>$2 AND NOT count_participated(d.org_id,d.id,$2)
        AND EXISTS(SELECT FROM member_role WHERE org_id=d.org_id AND member_id=$2 AND role_code='warehouse_supervisor')
        AND NOT EXISTS(SELECT FROM count_scope WHERE org_id=d.org_id AND count_doc_id=d.id AND frozen_by=$2)
    ) AS review,m.cost_access FROM stock_doc d JOIN member m ON m.org_id=d.org_id AND m.id=$2 WHERE d.org_id=$1 AND d.id=$3
)
SELECT jsonb_strip_nulls(jsonb_build_object('scope_id',r.scope_id,'bucket_id',r.bucket_id,'warehouse_id',r.warehouse_id,
    'sku_id',r.sku_id,'base_unit',k.base_unit,'tracking_mode',k.tracking_mode,'quality',b.quality,
    'lot_id',CASE WHEN k.tracking_mode='lot' THEN l.id END,'internal_no',CASE WHEN k.tracking_mode='lot' THEN l.internal_no END,
    'serial_id',CASE WHEN k.tracking_mode='serial' THEN l.id END,'serial_no',CASE WHEN k.tracking_mode='serial' THEN l.internal_no END,
    'counted_by',r.counted_by,'counted_at',r.counted_at,'version',r.version,'adjustment_line_id',r.adjustment_line_id,
    'book_qty',CASE WHEN a.review THEN r.book_qty::text END,'difference',CASE WHEN a.review THEN (r.actual_qty-r.book_qty)::qty::text END,
    'estimated_value_minor',CASE WHEN a.review AND a.cost_access THEN r.estimated_value_minor::text END,
    'entry_id',e.id,'delta_value_minor',CASE WHEN a.review AND a.cost_access THEN e.delta_value::text END))
    || jsonb_build_object('actual_qty',r.actual_qty::text)
FROM count_scope s JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(s.org_id,s.warehouse_id) AND g.member_id=$2
JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id) JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id)
JOIN lot l ON (l.org_id,l.id)=(r.org_id,r.lot_id) JOIN sku k ON (k.org_id,k.id)=(r.org_id,r.sku_id)
LEFT JOIN stock_entry e ON e.org_id=r.org_id AND e.doc_line_id=r.adjustment_line_id AND e.leg_no=1 CROSS JOIN access a
WHERE s.org_id=$1 AND s.count_doc_id=$3 ORDER BY s.warehouse_id,s.sku_id,r.bucket_id
