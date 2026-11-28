WITH buckets AS MATERIALIZED (
    SELECT b.*,w.system_managed,t.dispatch_line_id,
        CASE WHEN $14::boolean AND NOT w.system_managed THEN w.id END AS warehouse_group
    FROM stock_balance b JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id)
    LEFT JOIN transfer_line t ON w.system_managed AND (t.org_id,t.transit_warehouse_id)=(w.org_id,w.id)
    WHERE b.org_id=$1 AND ($5::uuid[] IS NULL OR b.sku_id=ANY($5)) AND
        ((NOT w.system_managed AND w.id=ANY($4)) OR ($6 AND w.system_managed AND
            (t.source_warehouse_id=ANY($4) OR t.destination_warehouse_id=ANY($4))))
), baselines AS MATERIALIZED (
    SELECT b.*,c.day AS baseline_day,c.entry_watermark,c.watermark_at,coalesce(c.on_hand,0) AS opening,coalesce(c.value,0) AS opening_value
    FROM buckets b LEFT JOIN LATERAL (
        SELECT c.business_date AS day,c.on_hand,c.value,c.entry_watermark,c.watermark_at FROM inventory_daily_balance c
        WHERE $7::date IS NOT NULL AND (c.org_id,c.warehouse_id,c.sku_id,c.lot_id,c.quality)=(b.org_id,b.warehouse_id,b.sku_id,b.lot_id,b.quality)
          AND c.business_date<$7 AND NOT EXISTS(SELECT FROM report_dirty r
            WHERE (r.org_id,r.warehouse_id,r.sku_id,r.lot_id,r.quality)=(b.org_id,b.warehouse_id,b.sku_id,b.lot_id,b.quality)
            AND r.business_date<=c.business_date)
        ORDER BY c.business_date DESC LIMIT 1
    ) c ON true
), facts AS MATERIALIZED (
    SELECT e.*,b.system_managed,b.warehouse_group,b.dispatch_line_id AS transit_origin,d.business_date,d.kind,d.doc_no,l.tracking_mode,l.loss_reason_code,
        coalesce(x.dispatch_line_id,original_dispatch.dispatch_line_id) AS dispatch_line_id,lot.internal_no,
        CASE WHEN $7 IS NOT NULL THEN d.business_date<$7 ELSE e.posted_at<$9::timestamptz END AS before_start,
        CASE WHEN $7 IS NOT NULL THEN d.business_date<$8::date ELSE e.posted_at<$10::timestamptz END AS before_end,
        CASE WHEN $7 IS NOT NULL THEN d.business_date>=$7 AND d.business_date<$8 ELSE e.posted_at>=$9 AND e.posted_at<$10 END AS in_period,
        (d.kind='loss' OR (NOT $13 AND d.kind='count_adjust' AND e.delta_qty<0) OR
            (d.kind='reversal' AND (original.kind='loss'
                OR (NOT $13 AND original.kind='count_adjust' AND e.delta_qty>0)))) AS loss,
        coalesce(r.original_line_id, returned.original_line_id) AS original_line_id
    FROM baselines b JOIN stock_entry e ON (e.org_id,e.bucket_id)=(b.org_id,b.id)
    JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id) JOIN stock_doc_line l ON (l.org_id,l.id)=(e.org_id,e.doc_line_id)
    JOIN lot ON (lot.org_id,lot.id)=(e.org_id,e.lot_id)
    LEFT JOIN reversal_source r ON (r.org_id,r.doc_line_id,r.effective_posting_id)=(e.org_id,e.doc_line_id,e.posting_id)
    LEFT JOIN return_source returned ON (returned.org_id,returned.doc_line_id)=(e.org_id,e.doc_line_id)
    LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(r.org_id,r.original_line_id)
    LEFT JOIN stock_doc original ON (original.org_id,original.id)=(orig.org_id,orig.doc_id)
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(e.org_id,e.doc_line_id)
    LEFT JOIN transfer_line original_dispatch ON (original_dispatch.org_id,original_dispatch.dispatch_line_id)=(e.org_id,e.doc_line_id)
    WHERE b.baseline_day IS NULL OR d.business_date>b.baseline_day
), movements AS (
    SELECT sku_id,warehouse_group,posting_id,doc_line_id,sum(delta_qty) AS change
    FROM facts WHERE in_period GROUP BY sku_id,warehouse_group,posting_id,doc_line_id
), turnover AS (
    SELECT sku_id,warehouse_group,sum(greatest(change,0)) AS inbound,sum(greatest(-change,0)) AS outbound
    FROM movements GROUP BY sku_id,warehouse_group
), balances AS (
    SELECT b.sku_id,b.warehouse_group,b.system_managed,b.opening+coalesce(sum(f.delta_qty) FILTER(WHERE f.before_start),0) AS opening,
        b.opening_value+coalesce(sum(f.delta_value) FILTER(WHERE f.before_start),0) AS opening_value,
        b.opening+coalesce(sum(f.delta_qty) FILTER(WHERE f.before_end),0) AS closing,b.opening_value+coalesce(sum(f.delta_value) FILTER(WHERE f.before_end),0) AS closing_value,
        b.opening+coalesce(sum(f.delta_qty),0)=b.on_hand AND (NOT $11 OR b.opening_value+coalesce(sum(f.delta_value),0)=b.value) AS consistent,
        coalesce(-sum(f.delta_qty) FILTER(WHERE f.in_period AND f.loss),0) AS losses,
        coalesce(-sum(f.delta_value) FILTER(WHERE f.in_period AND f.loss),0) AS loss_value
    FROM baselines b LEFT JOIN facts f ON f.bucket_id=b.id
    GROUP BY b.id,b.sku_id,b.warehouse_group,b.system_managed,b.opening,b.opening_value,b.on_hand,b.value
), balance_totals AS (
    SELECT sku_id,warehouse_group,bool_and(consistent) AS consistent,
        sum(opening) AS opening,sum(opening_value) AS opening_value,
        sum(closing) AS closing,sum(closing_value) AS closing_value,
        sum(losses) AS losses,sum(loss_value) AS loss_value,
        sum(closing) FILTER(WHERE system_managed) AS closing_transit,
        sum(closing_value) FILTER(WHERE system_managed) AS closing_transit_value
    FROM balances GROUP BY sku_id,warehouse_group
), summary_keys AS (
    SELECT sku_id,warehouse_group FROM balance_totals
    UNION
    SELECT requested.sku_id,scope.warehouse_group
    FROM unnest($5::uuid[]) AS requested(sku_id)
    CROSS JOIN (
        SELECT id AS warehouse_group FROM unnest($4::uuid[]) AS warehouses(id) WHERE $14
        UNION ALL SELECT NULL::uuid WHERE NOT $14
    ) scope
), summary AS (
    SELECT s.id,k.warehouse_group,
        jsonb_build_object('sku_id',s.id,'sku_name',s.name,'sku_specification',s.specification,'base_unit',s.base_unit) ||
        CASE WHEN NOT $14 THEN '{}'::jsonb
             WHEN k.warehouse_group IS NULL THEN '{"in_transit":true}'::jsonb
             ELSE jsonb_build_object('warehouse_id',w.id,'warehouse_name',w.name,'warehouse_code',w.code) END ||
        CASE WHEN b.consistent IS FALSE THEN jsonb_build_object('missing','INVENTORY_HISTORY_INCOMPLETE')
        ELSE jsonb_strip_nulls(jsonb_build_object(
        'opening_qty',coalesce(b.opening,0)::text,'closing_qty',coalesce(b.closing,0)::text,
        'inbound_qty',coalesce(t.inbound,0)::text,'outbound_qty',coalesce(t.outbound,0)::text,
        'loss_qty',coalesce(b.losses,0)::text,'closing_in_transit_qty',coalesce(b.closing_transit,0)::text,
        'opening_value_minor',CASE WHEN $11 THEN coalesce(b.opening_value,0)::text END,
        'closing_value_minor',CASE WHEN $11 THEN coalesce(b.closing_value,0)::text END,
        'loss_value_minor',CASE WHEN $11 THEN coalesce(b.loss_value,0)::text END,
        'closing_in_transit_value_minor',CASE WHEN $11 THEN coalesce(b.closing_transit_value,0)::text END)) END AS item
    FROM summary_keys k JOIN sku s ON (s.org_id,s.id)=($1,k.sku_id)
    LEFT JOIN warehouse w ON (w.org_id,w.id)=($1,k.warehouse_group)
    LEFT JOIN balance_totals b ON b.sku_id=k.sku_id AND b.warehouse_group IS NOT DISTINCT FROM k.warehouse_group
    LEFT JOIN turnover t ON t.sku_id=k.sku_id AND t.warehouse_group IS NOT DISTINCT FROM k.warehouse_group
), head AS (
    INSERT INTO report_snapshot(org_id,id,kind,params,summary,snapshot_at,watermark,status,row_count,expires_at,created_by)
    SELECT $1,$2,'inventory_period_summary',$12::jsonb || jsonb_build_object('history_incomplete',
            EXISTS(SELECT FROM summary WHERE item ? 'missing')),
        coalesce((SELECT jsonb_agg(item ORDER BY warehouse_group,id) FROM summary),'[]'),
        statement_timestamp(),(SELECT id::text FROM (SELECT id,posted_at FROM facts WHERE before_end UNION ALL
            SELECT entry_watermark,watermark_at FROM baselines WHERE entry_watermark IS NOT NULL) w ORDER BY posted_at DESC,id DESC LIMIT 1),'ready',
        (SELECT count(*) FROM facts WHERE in_period),statement_timestamp()+interval '15 minutes',$3
    RETURNING org_id,id
)
INSERT INTO report_snapshot_row(org_id,snapshot_id,row_no,data,field_tags)
SELECT h.org_id,h.id,row_number() OVER (ORDER BY f.posted_at,f.id),
    jsonb_strip_nulls(jsonb_build_object('entry_id',f.id,'posting_id',f.posting_id,'doc_id',f.doc_id,'doc_no',f.doc_no,'doc_kind',f.kind,
        'doc_line_id',f.doc_line_id,'original_line_id',f.original_line_id,'dispatch_line_id',coalesce(f.dispatch_line_id,f.transit_origin),
        'warehouse_id',CASE WHEN NOT f.system_managed THEN f.warehouse_id END,'in_transit',f.system_managed,
        'posted_at',f.posted_at,'business_date',f.business_date,'sku_id',f.sku_id,'base_unit',s.base_unit,'tracking_mode',f.tracking_mode,
        'lot_id',CASE WHEN f.tracking_mode='lot' THEN f.lot_id END,'internal_no',CASE WHEN f.tracking_mode='lot' THEN f.internal_no END,
        'serial_id',CASE WHEN f.tracking_mode='serial' THEN f.lot_id END,'serial_no',CASE WHEN f.tracking_mode='serial' THEN f.internal_no END,
        'quality',f.quality,'delta_qty',f.delta_qty::text,'delta_value_minor',CASE WHEN $11 THEN f.delta_value::text END,
        'loss',f.loss,'loss_reason_code',f.loss_reason_code)),
    '{"delta_value_minor":"cost"}'::jsonb
FROM facts f JOIN sku s ON s.org_id=f.org_id AND s.id=f.sku_id CROSS JOIN head h WHERE f.in_period
