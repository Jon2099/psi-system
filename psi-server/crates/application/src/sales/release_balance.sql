WITH bucket AS (
    UPDATE stock_balance SET reserved=reserved-$4::text::qty WHERE org_id=$1 AND id=$2 RETURNING org_id
)
INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,actor_ref,reason,occurred_at)
SELECT org_id,$5,$3,$6,$4::text::qty,$7,$8,clock_timestamp() FROM bucket
