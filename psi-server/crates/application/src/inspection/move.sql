WITH source AS (
    SELECT i.id, i.source_stock_line_id, l.sku_id, l.lot_id, l.warehouse_id, l.tracking_mode,
           l.sku_description, s.base_unit, b.id AS bucket_id,
           -- Allocate from the same pre-posting quantity and value for both dispositions.
           div(2::numeric*$14::bigint*($13::text::qty-b.on_hand+$7::text::qty)+$13::text::qty,
               2*$13::text::qty)::bigint - ($14::bigint-b.value) AS cost
    FROM inspection i
    JOIN stock_doc_line l ON (l.org_id,l.id)=(i.org_id,i.source_stock_line_id)
    JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
    JOIN stock_balance b ON (b.org_id,b.warehouse_id,b.sku_id,b.lot_id)=(l.org_id,l.warehouse_id,l.sku_id,l.lot_id)
    WHERE i.org_id=$1 AND i.id=$2 AND b.quality='pending' AND b.on_hand-b.reserved >= $7::text::qty
    FOR UPDATE OF b
), debit AS (
    UPDATE stock_balance b SET on_hand=b.on_hand-$7::text::qty,value=b.value-s.cost FROM source s
    WHERE b.org_id=$1 AND b.id=s.bucket_id RETURNING b.id
), credit AS (
    INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
    SELECT $1,$10,s.warehouse_id,s.sku_id,s.lot_id,s.tracking_mode,$6,$7::text::qty,s.cost
    FROM source s JOIN debit d ON d.id=s.bucket_id
    ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality) DO UPDATE
    SET on_hand=stock_balance.on_hand+excluded.on_hand,value=stock_balance.value+excluded.value
    RETURNING id
), line AS (
    INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,
        base_per_unit,sku_description,tracking_mode,source_bucket_id,target_bucket_id,target_quality,quality_reason)
    SELECT $1,$5,$3,$9,s.warehouse_id,s.sku_id,s.lot_id,$7::text::qty,s.base_unit,$7::text::qty,1,
           s.sku_description,s.tracking_mode,s.bucket_id,c.id,$6,'inspection'
    FROM source s CROSS JOIN credit c RETURNING *
), link AS (
    INSERT INTO inspection_disposition(org_id,inspection_id,doc_id,doc_line_id,outcome)
    SELECT $1,$2,$3,id,$6 FROM line RETURNING doc_line_id
), legs AS (
    INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,
        delta_qty,delta_value,posted_at)
    SELECT $1,leg.id,$4,$3,l.id,leg.n,leg.bucket,l.warehouse_id,leg.quality,l.sku_id,l.lot_id,leg.qty,leg.cost,$8
    FROM line l CROSS JOIN source s CROSS JOIN LATERAL (VALUES
        ($11::uuid,1,l.source_bucket_id,'pending',-l.base_qty,-s.cost),
        ($12::uuid,2,l.target_bucket_id,$6,l.base_qty,s.cost)) leg(id,n,bucket,quality,qty,cost)
    RETURNING *
), dirty AS (
    INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality)
    SELECT e.org_id,d.business_date,e.warehouse_id,e.sku_id,e.lot_id,e.quality
    FROM legs e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
    ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date)
    DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at
)
SELECT doc_line_id FROM link
