WITH corrected AS (
    INSERT INTO trade_line(org_id,doc_line_id,posting_id,doc_id,original_line_id,purchase_line_id,sales_line_id,
        base_qty,net_price_per_base,amount_minor,cost_minor)
    SELECT s.org_id,s.doc_line_id,$3,$2,t.doc_line_id,t.purchase_line_id,t.sales_line_id,
           t.base_qty,t.net_price_per_base,t.amount_minor,t.cost_minor
    FROM reversal_source s JOIN trade_line t ON (t.org_id,t.doc_line_id)=(s.org_id,s.original_line_id)
    WHERE s.org_id=$1 AND s.doc_id=$2 RETURNING *
)
SELECT jsonb_build_object('line_id',doc_line_id,'order_line_id',coalesce(purchase_line_id,sales_line_id),
    'original_line_id',original_line_id,'amount_minor',amount_minor::text,'cost_minor',cost_minor::text)
FROM corrected ORDER BY doc_line_id
