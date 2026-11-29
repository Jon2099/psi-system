WITH order_header AS (
    SELECT partner_id, currency FROM purchase_order WHERE $4 = 'purchase' AND org_id = $1 AND id = $3
    UNION ALL
    SELECT partner_id, currency FROM sales_order WHERE $4 = 'sales' AND org_id = $1 AND id = $3
), order_lines AS (
    SELECT l.id, l.line_no, l.sku_id, l.warehouse_id, l.ordered, l.received AS fulfilled, l.closed
    FROM purchase_order_line l WHERE $4 = 'purchase' AND l.org_id = $1 AND l.order_id = $3
    UNION ALL
    SELECT l.id, l.line_no, l.sku_id, l.warehouse_id, l.ordered, l.shipped, l.closed
    FROM sales_order_line l WHERE $4 = 'sales' AND l.org_id = $1 AND l.order_id = $3
), visible AS (
    SELECT l.*, s.base_unit FROM order_lines l
    JOIN warehouse_grant g ON g.org_id = $1 AND g.member_id = $2 AND g.warehouse_id = l.warehouse_id
    JOIN sku s ON s.org_id = $1 AND s.id = l.sku_id
), fulfillment AS (
    SELECT l.id, l.line_no, l.sku_id, l.warehouse_id, l.base_unit,
        l.ordered::text AS ordered_qty,
        CASE WHEN $5::timestamptz IS NULL THEN l.fulfilled::text END AS fulfilled_qty,
        CASE WHEN $5 IS NULL THEN l.closed::text END AS closed_qty,
        CASE WHEN $5 IS NULL THEN (l.ordered-l.fulfilled-l.closed)::qty::text END AS remaining_qty,
        CASE WHEN $5 IS NULL THEN coalesce(p.returned, 0)::qty::text END AS returned_qty,
        coalesce(p.refs, '[]') AS postings,
        CASE WHEN $6::bool THEN coalesce(p.sales_documents,'[]') END AS sales_documents
    FROM visible l
    LEFT JOIN LATERAL (
        SELECT sum(t.base_qty) FILTER (WHERE p.trade_type IN ('purchase_return','sales_return')
            AND NOT EXISTS (SELECT FROM reversal_source r WHERE r.org_id=$1
                AND r.original_line_id=t.doc_line_id AND r.effective_posting_id IS NOT NULL)) AS returned,
            jsonb_agg(jsonb_strip_nulls(jsonb_build_object('posting_id',t.posting_id,'line_id',t.doc_line_id,
                'kind',p.trade_type,'finance_status',CASE WHEN $5 IS NULL THEN p.finance_status END,
                'original_line_id',t.original_line_id,'base_qty',CASE WHEN $5 IS NOT NULL THEN t.base_qty::text END,
                'posted_at',CASE WHEN $5 IS NOT NULL THEN posted.posted_at END))
                ORDER BY t.posting_id,t.doc_line_id) AS refs,
            jsonb_agg(jsonb_strip_nulls(jsonb_build_object('doc_no',doc.doc_no,'kind',p.trade_type,
                'quantity',t.base_qty::text,'original_shipment_no',original.doc_no))
                ORDER BY posted.posted_at,t.doc_line_id) FILTER (
                    WHERE $6 AND p.trade_type IN ('shipment','sales_return') AND NOT EXISTS (
                        SELECT FROM reversal_source r WHERE r.org_id=$1 AND r.original_line_id=t.doc_line_id
                            AND r.effective_posting_id IS NOT NULL)
                ) AS sales_documents
        FROM trade_line t JOIN trade_posting p ON (p.org_id,p.posting_id)=(t.org_id,t.posting_id)
        JOIN posting posted ON (posted.org_id,posted.id)=(p.org_id,p.posting_id)
        JOIN stock_doc_line d ON (d.org_id,d.id)=(t.org_id,t.doc_line_id)
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(d.org_id,d.warehouse_id) AND g.member_id=$2
        LEFT JOIN stock_doc doc ON $6 AND (doc.org_id,doc.id)=(d.org_id,d.doc_id)
        LEFT JOIN stock_doc_line original_line ON $6 AND p.trade_type='sales_return'
            AND (original_line.org_id,original_line.id)=(t.org_id,t.original_line_id)
        LEFT JOIN warehouse_grant original_grant ON (original_grant.org_id,original_grant.warehouse_id)=(original_line.org_id,original_line.warehouse_id)
            AND original_grant.member_id=$2
        LEFT JOIN stock_doc original ON original_grant.member_id IS NOT NULL
            AND original.kind='shipment' AND (original.org_id,original.id)=(original_line.org_id,original_line.doc_id)
        WHERE t.org_id=$1 AND (($4='purchase' AND t.purchase_line_id=l.id) OR ($4='sales' AND t.sales_line_id=l.id))
            AND ($5 IS NULL OR posted.posted_at<$5)
    ) p ON true
)
SELECT jsonb_build_object('order_id',$3::uuid,'order_kind',$4::text,
    'partner_id',(SELECT partner_id FROM order_header),'currency',(SELECT currency FROM order_header),
    'coverage', CASE WHEN count(*) = (SELECT count(*) FROM order_lines) THEN 'complete' ELSE 'partial' END,
    'rows', jsonb_agg((to_jsonb(f) - 'id' - 'sales_documents') || jsonb_build_object('line_id', f.id)
        || CASE WHEN $6 THEN jsonb_build_object('sales_documents',f.sales_documents) ELSE '{}'::jsonb END ORDER BY f.line_no))
    || CASE WHEN $5 IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('as_of',$5) END
FROM fulfillment f HAVING count(*) > 0
