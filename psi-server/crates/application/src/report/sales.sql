WITH orders AS MATERIALIZED (
    SELECT o.id AS order_id,o.doc_no AS order_no,o.partner_id AS customer_id,o.business_date,o.confirmed_at,o.status,o.version,
        l.id AS order_line_id,l.warehouse_id,l.sku_id,l.ordered,l.net_minor
    FROM sales_order o JOIN sales_order_line l ON (l.org_id,l.order_id)=(o.org_id,o.id)
    WHERE o.org_id=$1 AND l.warehouse_id=ANY($4) AND ($5::uuid[] IS NULL OR l.sku_id=ANY($5))
        AND ($10::uuid IS NULL OR o.partner_id=$10) AND ($11::uuid IS NULL OR o.id=$11)
), confirmations AS (
    SELECT o.*,o.confirmed_at IS NULL AND ($6::date IS NULL OR o.status='cancelled') AS missing
    FROM orders o
    WHERE (o.confirmed_at IS NOT NULL OR o.status IN ('confirmed','closed') OR (o.status='cancelled' AND o.version>2))
        AND CASE WHEN $6 IS NOT NULL THEN o.business_date >= $6 AND o.business_date < $7::date
            ELSE o.confirmed_at IS NULL OR (o.confirmed_at >= $8::timestamptz AND o.confirmed_at < $9::timestamptz) END
), trade_effects AS (
    SELECT org_id,sales_line_id,doc_line_id,posting_id,doc_id,original_line_id,base_qty,amount_minor,cost_minor
    FROM trade_line WHERE org_id=$1 AND sales_line_id IS NOT NULL
    UNION ALL
    -- The inverse of a rejected shipment/return affects sales on the correction date, even without a finance entry.
    SELECT r.org_id,t.sales_line_id,r.doc_line_id,r.effective_posting_id,r.doc_id,r.original_line_id,t.base_qty,t.amount_minor,t.cost_minor
    FROM rejected_trade_correction c JOIN reversal_source r ON (r.org_id,r.doc_id)=(c.org_id,c.doc_id)
    JOIN trade_line t ON (t.org_id,t.doc_line_id,t.posting_id)=(r.org_id,r.original_line_id,c.original_posting_id)
    WHERE c.org_id=$1 AND c.replacement_doc_id IS NOT NULL AND t.sales_line_id IS NOT NULL
), trade AS (
    SELECT o.*,t.doc_line_id,t.posting_id,t.doc_id,t.original_line_id,t.base_qty,t.amount_minor,t.cost_minor,
        d.kind,d.doc_no,d.business_date AS doc_day,p.posted_at,
        CASE WHEN d.kind='shipment' OR (d.kind='reversal' AND original.kind='sales_return') THEN 1 ELSE -1 END AS sign
    FROM orders o JOIN trade_effects t ON t.org_id=$1 AND t.sales_line_id=o.order_line_id
    JOIN posting p ON (p.org_id,p.id,p.doc_id)=(t.org_id,t.posting_id,t.doc_id)
    JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
    LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(t.org_id,t.original_line_id)
    LEFT JOIN stock_doc original ON (original.org_id,original.id)=(orig.org_id,orig.doc_id)
    WHERE (d.kind IN ('shipment','sales_return') OR (d.kind='reversal' AND original.kind IN ('shipment','sales_return')))
        AND CASE WHEN $6 IS NOT NULL THEN d.business_date >= $6 AND d.business_date < $7
            ELSE p.posted_at >= $8 AND p.posted_at < $9 END
), losses AS (
    SELECT e.id,e.sku_id,coalesce(t.destination_warehouse_id,e.warehouse_id) AS warehouse_id,t.dispatch_line_id IS NOT NULL AS in_transit,
        e.doc_id,e.doc_line_id,e.posting_id,r.original_line_id,e.posted_at,e.delta_value,d.business_date,d.doc_no,d.kind
    FROM stock_entry e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
    LEFT JOIN transfer_line t ON (t.org_id,t.transit_warehouse_id)=(e.org_id,e.warehouse_id)
    LEFT JOIN reversal_source r ON (r.org_id,r.doc_line_id,r.effective_posting_id)=(e.org_id,e.doc_line_id,e.posting_id)
    LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(r.org_id,r.original_line_id)
    LEFT JOIN stock_doc original ON (original.org_id,original.id)=(orig.org_id,orig.doc_id)
    WHERE e.org_id=$1 AND $10 IS NULL AND $11 IS NULL AND coalesce(t.destination_warehouse_id,e.warehouse_id)=ANY($4)
        AND ($5 IS NULL OR e.sku_id=ANY($5))
        AND (d.kind='loss' OR (d.kind='count_adjust' AND e.delta_qty<0) OR
            (d.kind='reversal' AND (original.kind='loss' OR (original.kind='count_adjust' AND e.delta_qty>0))))
        AND CASE WHEN $6 IS NOT NULL THEN d.business_date >= $6 AND d.business_date < $7
            ELSE e.posted_at >= $8 AND e.posted_at < $9 END
), facts AS MATERIALIZED (
    SELECT sku_id,warehouse_id,customer_id,order_id,order_line_id AS id,confirmed_at AS event_at,business_date,
        CASE WHEN missing THEN 'confirmation_time_missing' ELSE 'order_confirmed' END AS source,
        missing,CASE WHEN NOT missing THEN ordered END AS order_qty,CASE WHEN NOT missing THEN net_minor END AS order_amount,
        NULL::numeric AS sold_qty,NULL::bigint AS sales,NULL::bigint AS cost,NULL::bigint AS loss,
        jsonb_build_object('order_no',order_no,'order_line_id',order_line_id) AS links
    FROM confirmations
    UNION ALL
    SELECT sku_id,warehouse_id,customer_id,order_id,doc_line_id,posted_at,doc_day,kind,false,NULL,NULL,
        sign*base_qty,sign*amount_minor,sign*cost_minor,NULL,
        jsonb_build_object('order_no',order_no,'order_line_id',order_line_id,'doc_id',doc_id,'doc_no',doc_no,
            'doc_line_id',doc_line_id,'posting_id',posting_id,'original_line_id',original_line_id)
    FROM trade
    UNION ALL
    SELECT sku_id,warehouse_id,NULL,NULL,id,posted_at,business_date,'inventory_loss',false,NULL,NULL,NULL,NULL,NULL,-delta_value,
        jsonb_build_object('doc_id',doc_id,'doc_no',doc_no,'doc_line_id',doc_line_id,'posting_id',posting_id,
            'original_line_id',original_line_id,'entry_id',id,'in_transit',in_transit)
    FROM losses
), groups AS (
    SELECT sku_id,CASE $12::jsonb->>'group_by' WHEN 'customer' THEN customer_id WHEN 'order' THEN order_id
        WHEN 'warehouse' THEN warehouse_id END AS dimension,
        bool_or(missing) AS missing,sum(order_qty) AS order_qty,sum(order_amount) AS order_amount,
        sum(sold_qty) AS sold_qty,sum(sales) AS sales,sum(cost) AS cost,sum(loss) AS loss
    FROM facts GROUP BY 1,2
), summary AS (
    SELECT s.id,g.dimension,jsonb_strip_nulls(jsonb_build_object('sku_id',s.id,'sku_name',s.name,'base_unit',s.base_unit,
        'warehouse_id',CASE WHEN $12->>'group_by'='warehouse' THEN g.dimension END,
        'order_id',CASE WHEN $12->>'group_by'='order' THEN g.dimension END,
        'customer_id',CASE WHEN $12->>'group_by'='customer' THEN g.dimension END,
        'unattributed_loss',CASE WHEN $12->>'group_by' IN ('order','customer') AND g.dimension IS NULL THEN true END,
        'order_time_missing',nullif(g.missing,false),'ordered_qty',CASE WHEN g.missing IS NOT TRUE THEN coalesce(g.order_qty,0)::text END,
        'confirmed_amount_minor',CASE WHEN g.missing IS NOT TRUE THEN coalesce(g.order_amount,0)::text END,
        'net_sold_qty',coalesce(g.sold_qty,0)::text,'net_sales_minor',coalesce(g.sales,0)::text,
        'sales_cost_minor',coalesce(g.cost,0)::text,'contribution_minor',(coalesce(g.sales,0)-coalesce(g.cost,0))::text,
        'loss_value_minor',CASE WHEN $10 IS NULL AND $11 IS NULL AND ($12->>'group_by' NOT IN ('order','customer') OR g.dimension IS NULL)
            THEN coalesce(g.loss,0)::text END)) AS item
    FROM sku s LEFT JOIN groups g ON g.sku_id=s.id
    WHERE s.org_id=$1 AND (g.sku_id IS NOT NULL OR (s.id=ANY($5) AND $12->>'group_by'='sku'))
), head AS (
    INSERT INTO report_snapshot(org_id,id,kind,params,summary,snapshot_at,watermark,status,row_count,expires_at,created_by)
    SELECT $1,$2,'sales_contribution',$12,coalesce((SELECT jsonb_agg(item ORDER BY id,dimension NULLS LAST) FROM summary),'[]'),
        statement_timestamp(),(SELECT id::text FROM facts WHERE event_at IS NOT NULL ORDER BY event_at DESC,id DESC LIMIT 1),
        'ready',(SELECT count(*) FROM facts),statement_timestamp()+interval '15 minutes',$3
    RETURNING org_id,id
)
INSERT INTO report_snapshot_row(org_id,snapshot_id,row_no,data,field_tags)
SELECT h.org_id,h.id,row_number() OVER (ORDER BY f.event_at NULLS LAST,f.source,f.id),
    jsonb_strip_nulls(f.links || jsonb_build_object('source',f.source,'event_at',f.event_at,'business_date',f.business_date,
        'sku_id',f.sku_id,'base_unit',s.base_unit,'warehouse_id',f.warehouse_id,'customer_id',f.customer_id,'order_id',f.order_id,
        'ordered_qty',f.order_qty::text,'confirmed_amount_minor',f.order_amount::text,'net_sold_qty',f.sold_qty::text,
        'net_sales_minor',f.sales::text,'sales_cost_minor',f.cost::text,'loss_value_minor',f.loss::text)),
    '{"sales_cost_minor":"cost","loss_value_minor":"cost"}'::jsonb
FROM facts f JOIN sku s ON s.org_id=$1 AND s.id=f.sku_id CROSS JOIN head h
