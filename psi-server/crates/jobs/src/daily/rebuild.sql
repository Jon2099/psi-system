-- Rebuild this bucket from posted facts at one snapshot. Existing checkpoints and empty closing days
-- remain readable even when a backdated correction moves a historical balance.
WITH per_day AS (
    SELECT d.business_date,sum(e.delta_qty) AS qty,sum(e.delta_value) AS cents,max(e.id::text)::uuid AS fingerprint
    FROM stock_entry e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
    WHERE e.org_id=$1 AND e.bucket_id=$2 AND d.business_date<=$8 GROUP BY d.business_date
), checkpoints(day) AS (
    SELECT business_date FROM per_day WHERE business_date>=$7
    UNION SELECT business_date FROM inventory_daily_balance
        WHERE org_id=$1 AND warehouse_id=$3 AND sku_id=$4 AND lot_id=$5 AND quality=$6 AND business_date BETWEEN $7 AND $8
    UNION SELECT unnest($9::date[])
    UNION SELECT $8::date
), opening AS (
    SELECT coalesce(sum(qty),0) AS qty,coalesce(sum(cents),0) AS cents FROM per_day WHERE business_date<$7
)
SELECT c.day,(o.qty+sum(coalesce(p.qty,0)) OVER (ORDER BY c.day))::qty::text AS quantity,
    (o.cents+sum(coalesce(p.cents,0)) OVER (ORDER BY c.day))::bigint AS value,p.fingerprint AS watermark,e.posted_at AS watermark_at
FROM checkpoints c CROSS JOIN opening o LEFT JOIN per_day p ON p.business_date=c.day
LEFT JOIN stock_entry e ON e.org_id=$1 AND e.id=p.fingerprint ORDER BY c.day
