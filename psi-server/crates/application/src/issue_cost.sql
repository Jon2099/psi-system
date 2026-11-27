-- Use the bucket value at the start of this posting so splitting its picks cannot change its cost.
WITH prior AS (
    SELECT coalesce(-sum(delta_qty),0) AS qty,coalesce(-sum(delta_value),0) AS cost
    FROM stock_entry WHERE org_id=$1 AND posting_id=$3 AND bucket_id=$2
), apportioned AS (
    SELECT b.id,div(2*(p.qty+$4::text::qty)*(b.value+p.cost)+b.on_hand+p.qty,
                    2*(b.on_hand+p.qty))-p.cost AS cost
    FROM stock_balance b CROSS JOIN prior p
    WHERE b.org_id=$1 AND b.id=$2 AND b.on_hand>=$4::text::qty
      AND CASE WHEN $5 THEN b.quality='qualified' AND b.reserved>=$4::text::qty ELSE b.on_hand-b.reserved>=$4::text::qty END
)
UPDATE stock_balance b SET on_hand=b.on_hand-$4::text::qty,reserved=b.reserved-CASE WHEN $5 THEN $4::text::qty ELSE 0 END,value=b.value-a.cost
FROM apportioned a WHERE b.org_id=$1 AND b.id=a.id RETURNING a.cost::bigint
