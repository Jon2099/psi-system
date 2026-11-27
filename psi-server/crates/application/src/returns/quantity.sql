-- Preview includes earlier rows of this draft. Posting counts only rows with an effective trade snapshot.
WITH history AS (
    SELECT coalesce(sum(l.base_qty),0) AS qty,
           coalesce(sum(l.unit_qty) FILTER (WHERE l.unit_code=src.unit_code),0) AS units,
           coalesce(sum(l.base_qty) FILTER (WHERE l.unit_code=src.unit_code),0) AS packed_qty,
           coalesce(sum(t.amount_minor),0) AS amount,coalesce(sum(t.cost_minor),0) AS cost
    FROM return_source r
    JOIN stock_doc_line l ON (l.org_id,l.id)=(r.org_id,r.doc_line_id)
    JOIN stock_doc_line src ON (src.org_id,src.id)=(r.org_id,r.original_line_id)
    LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
    WHERE r.org_id=$1 AND r.original_line_id=$2 AND (t.doc_line_id IS NOT NULL OR l.doc_id=$3)
      AND NOT EXISTS (SELECT FROM reversal_source x WHERE x.org_id=l.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL)
), proposed AS (
    SELECT h.*,src.base_qty AS original_qty,src.unit_qty AS original_units,t.sales_line_id,t.amount_minor,t.cost_minor,
           CASE WHEN $4 THEN div(2*(h.units+$5::text::qty)*src.base_qty*power(10::numeric,$7::integer)+src.unit_qty,
                                 2*src.unit_qty)/power(10::numeric,$7::integer)-h.packed_qty ELSE $6::text::qty END AS delta
    FROM history h,stock_doc_line src JOIN trade_line t ON (t.org_id,t.doc_line_id)=(src.org_id,src.id)
    WHERE src.org_id=$1 AND src.id=$2
)
SELECT delta::qty::text AS qty,
       (div(2*(qty+delta)*amount_minor+original_qty,2*original_qty)-amount)::bigint AS amount,
       CASE WHEN sales_line_id IS NOT NULL THEN (div(2*(qty+delta)*cost_minor+original_qty,2*original_qty)-cost)::bigint ELSE 0 END AS cost
FROM proposed WHERE delta>0 AND qty+delta+coalesce((
    SELECT sum(d.quantity) FROM recall_disposition d WHERE d.org_id=$1 AND d.shipment_line_id=$2 AND d.kind='destroyed'
),0)<=original_qty AND (NOT $8 OR units+$5::text::qty<=original_units)
