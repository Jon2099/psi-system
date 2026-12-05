
-- Match the write path: count effective posted returns and quantities destroyed in a recall.
LEFT JOIN LATERAL (
    SELECT greatest(0, l.base_qty - coalesce((
        SELECT sum(returned.base_qty)
        FROM return_source source
        JOIN stock_doc_line returned ON (returned.org_id,returned.id)=(source.org_id,source.doc_line_id)
        JOIN trade_line posted ON (posted.org_id,posted.doc_line_id)=(returned.org_id,returned.id)
        WHERE (source.org_id,source.original_line_id)=(l.org_id,l.id)
          AND NOT EXISTS (SELECT FROM reversal_source x WHERE (x.org_id,x.original_line_id)=(returned.org_id,returned.id)
                          AND x.effective_posting_id IS NOT NULL)
    ),0) - coalesce((
        SELECT sum(d.quantity) FROM recall_disposition d
        WHERE (d.org_id,d.shipment_line_id)=(l.org_id,l.id) AND d.kind='destroyed'
    ),0))::qty::text AS remaining
    WHERE t.doc_line_id IS NOT NULL
      AND NOT EXISTS (SELECT FROM reversal_source x WHERE (x.org_id,x.original_line_id)=(l.org_id,l.id)
                      AND x.effective_posting_id IS NOT NULL)
      AND NOT EXISTS (SELECT FROM reversal_request r WHERE (r.org_id,r.original_posting_id)=(t.org_id,t.posting_id)
                      AND r.state IN ('acquiring','held','cancelling'))
) return_quantity ON true
WHERE l.org_id = $1 AND l.doc_id = $3
ORDER BY l.line_no
