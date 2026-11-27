WITH order_lines AS (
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
        l.ordered::text AS ordered_qty, l.fulfilled::text AS fulfilled_qty, l.closed::text AS closed_qty,
        (l.ordered-l.fulfilled-l.closed)::qty::text AS remaining_qty,
        coalesce(p.returned, 0)::qty::text AS returned_qty, coalesce(p.refs, '[]') AS postings
    FROM visible l
    LEFT JOIN LATERAL (
        SELECT sum(t.base_qty) FILTER (WHERE p.trade_type IN ('purchase_return','sales_return')
            AND NOT EXISTS (SELECT FROM reversal_source r WHERE r.org_id=$1
                AND r.original_line_id=t.doc_line_id AND r.effective_posting_id IS NOT NULL)) AS returned,
            jsonb_agg(jsonb_strip_nulls(jsonb_build_object('posting_id',t.posting_id,'line_id',t.doc_line_id,
                'kind',p.trade_type,'finance_status',p.finance_status,'original_line_id',t.original_line_id))
                ORDER BY t.posting_id,t.doc_line_id) AS refs
        FROM trade_line t JOIN trade_posting p ON (p.org_id,p.posting_id)=(t.org_id,t.posting_id)
        JOIN stock_doc_line d ON (d.org_id,d.id)=(t.org_id,t.doc_line_id)
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(d.org_id,d.warehouse_id) AND g.member_id=$2
        WHERE t.org_id=$1 AND (($4='purchase' AND t.purchase_line_id=l.id) OR ($4='sales' AND t.sales_line_id=l.id))
    ) p ON true
)
SELECT jsonb_build_object('order_id',$3::uuid,'order_kind',$4::text,
    'coverage', CASE WHEN count(*) = (SELECT count(*) FROM order_lines) THEN 'complete' ELSE 'partial' END,
    'rows', jsonb_agg((to_jsonb(f) - 'id') || jsonb_build_object('line_id', f.id) ORDER BY f.line_no))
FROM fulfillment f HAVING count(*) > 0
