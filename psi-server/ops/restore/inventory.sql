WITH ledger AS (
    SELECT bucket_id,sum(delta_qty) AS qty,sum(delta_value) AS value FROM stock_entry WHERE org_id=:'org' GROUP BY bucket_id
), holds AS (
    SELECT bucket_id,sum(allocated-released-shipped) AS qty FROM reservation
    WHERE org_id=:'org' AND state IN ('active','pending_realloc') GROUP BY bucket_id
), buckets AS (
    SELECT b.id,(b.on_hand,b.value,b.reserved) IS DISTINCT FROM
        (coalesce(l.qty,0),coalesce(l.value,0),coalesce(h.qty,0)) AS mismatch
    FROM stock_balance b LEFT JOIN ledger l ON l.bucket_id=b.id LEFT JOIN holds h ON h.bucket_id=b.id WHERE b.org_id=:'org'
), movements AS (
    SELECT p.id,l.id AS line_id,(
        src.bucket_id=l.source_bucket_id AND dst.bucket_id=l.target_bucket_id AND src.delta_qty=-l.base_qty
        AND dst.delta_qty=l.base_qty AND src.delta_value=-dst.delta_value
        AND NOT EXISTS(SELECT FROM stock_entry extra WHERE (extra.org_id,extra.posting_id,extra.doc_line_id)=(l.org_id,p.id,l.id) AND extra.leg_no>2)
        AND CASE d.kind
            WHEN 'quality_change' THEN src.warehouse_id=l.warehouse_id AND dst.warehouse_id=l.warehouse_id
                AND src.quality='pending' AND dst.quality=disp.outcome AND dst.quality=l.target_quality
            WHEN 'transfer_dispatch' THEN src.bucket_id=t.planned_bucket_id AND src.warehouse_id=t.source_warehouse_id
                AND dst.warehouse_id=t.transit_warehouse_id AND src.quality=dst.quality
            WHEN 'transfer_receive' THEN src.warehouse_id=t.transit_warehouse_id AND dst.warehouse_id=t.destination_warehouse_id AND x.action='receive'
            WHEN 'transfer_back' THEN src.warehouse_id=t.transit_warehouse_id AND dst.warehouse_id=t.source_warehouse_id AND x.action='send_back'
        END) IS DISTINCT FROM true AS mismatch
    FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
    JOIN stock_doc_line l ON (l.org_id,l.doc_id)=(d.org_id,d.id)
    LEFT JOIN stock_entry src ON (src.org_id,src.posting_id,src.doc_line_id,src.leg_no)=(l.org_id,p.id,l.id,1)
    LEFT JOIN stock_entry dst ON (dst.org_id,dst.posting_id,dst.doc_line_id,dst.leg_no)=(l.org_id,p.id,l.id,2)
    LEFT JOIN inspection_disposition disp ON (disp.org_id,disp.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN transfer_line t ON t.org_id=l.org_id AND t.dispatch_line_id=coalesce(x.dispatch_line_id,l.id)
    WHERE p.org_id=:'org' AND d.kind IN ('quality_change','transfer_dispatch','transfer_receive','transfer_back')
)
SELECT json_build_object('org_exists',EXISTS(SELECT FROM organization WHERE id=:'org'),
    'stock_buckets',(SELECT count(*) FROM buckets),'mismatched_buckets',(SELECT count(*) FROM buckets WHERE mismatch),
    'bucket_examples',(SELECT array(SELECT id FROM buckets WHERE mismatch ORDER BY id LIMIT 10)),
    'paired_movement_lines',(SELECT count(*) FROM movements),'mismatched_movements',(SELECT count(*) FROM movements WHERE mismatch),
    'movement_examples',(SELECT array(SELECT line_id FROM movements WHERE mismatch ORDER BY line_id LIMIT 10)));
