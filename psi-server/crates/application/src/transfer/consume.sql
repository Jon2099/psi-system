WITH cost AS (
    SELECT b.id, div(2*(t.dispatched-b.on_hand+$4::text::qty)*e.delta_value+t.dispatched,2*t.dispatched)
        -(e.delta_value-b.value) AS cents
    FROM transfer_line t JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
    JOIN stock_balance b ON (b.org_id,b.id)=(e.org_id,e.bucket_id)
    WHERE t.org_id=$1 AND t.dispatch_line_id=$2 AND b.id=$3 AND b.warehouse_id=t.transit_warehouse_id
      AND NOT EXISTS(SELECT FROM reversal_source r WHERE r.org_id=t.org_id AND r.original_line_id=t.dispatch_line_id AND r.effective_posting_id IS NOT NULL)
      AND t.dispatched=e.delta_qty AND b.on_hand=t.dispatched-t.received-t.sent_back-t.lost AND b.reserved=0 AND b.on_hand>=$4::text::qty
)
UPDATE stock_balance b SET on_hand=b.on_hand-$4::text::qty,value=b.value-cost.cents FROM cost
WHERE b.org_id=$1 AND b.id=cost.id AND cost.cents BETWEEN 0 AND b.value RETURNING cost.cents::bigint
