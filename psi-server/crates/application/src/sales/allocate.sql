WITH eligible AS (
    SELECT b.id AS bucket_id,b.lot_id,b.tracking_mode,lot.internal_no,lot.expires_on,lot.first_received_at,
           b.on_hand-b.reserved AS available
    FROM stock_balance b
    JOIN lot ON (lot.org_id,lot.id)=(b.org_id,b.lot_id)
    WHERE b.org_id=$1 AND b.id=ANY($2) AND b.quality='qualified' AND b.on_hand>b.reserved
      AND lot.recall_status='clear'
      AND (NOT $3::boolean OR (lot.verified_at IS NOT NULL AND lot.expires_on-$4::date >= $5))
      AND NOT EXISTS (
          SELECT FROM reservation r WHERE r.org_id=b.org_id AND r.bucket_id=b.id AND r.sales_line_id=$6
            AND (r.state='pending_realloc' OR (r.state='active' AND r.expires_at<=$8))
      )
), ranked AS (
    SELECT *,coalesce(sum(available) OVER (
        ORDER BY CASE WHEN $3 THEN expires_on END,first_received_at,lot_id
        ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING),0) AS preceding_qty
    FROM eligible
), picked AS (
    SELECT *,least(available,$7::text::qty-preceding_qty) AS take FROM ranked WHERE preceding_qty<$7::text::qty
)
SELECT bucket_id,lot_id,tracking_mode,internal_no,expires_on,take::qty::text AS quantity,
       sum(take) OVER ()=$7::text::qty AS fulfilled
FROM picked ORDER BY preceding_qty
