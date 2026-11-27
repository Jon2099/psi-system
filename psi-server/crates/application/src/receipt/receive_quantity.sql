-- Prior receipts and their effective correction records are read under the source order-line lock.
WITH allocated AS (
    SELECT coalesce(sum(t.amount_minor), 0) AS cents
    FROM trade_line t JOIN trade_posting h USING (org_id, posting_id, doc_id)
    WHERE t.org_id = $1 AND t.purchase_line_id = $2 AND h.trade_type = 'receipt'
      AND NOT EXISTS (SELECT FROM reversal_source r WHERE r.org_id = t.org_id
                      AND r.original_line_id = t.doc_line_id AND r.effective_posting_id IS NOT NULL)
)
UPDATE purchase_order_line l SET received = received + $3::text::qty
FROM allocated
WHERE l.org_id = $1 AND l.id = $2 AND l.received + l.closed + $3::text::qty <= l.ordered
RETURNING least(l.net_minor - allocated.cents,
                greatest(0, div(2 * l.received * l.net_minor + l.ordered, 2 * l.ordered) - allocated.cents))::bigint
