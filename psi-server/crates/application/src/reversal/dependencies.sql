WITH dependent_docs AS (
    SELECT d.doc_id FROM return_source s
    JOIN stock_doc_line d ON (d.org_id,d.id)=(s.org_id,s.doc_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.doc_id)
    WHERE s.org_id=$1 AND s.original_line_id=ANY($2) AND NOT EXISTS (
        SELECT FROM reversal_source r WHERE (r.org_id,r.original_line_id)=(d.org_id,d.id) AND r.effective_posting_id IS NOT NULL)
    UNION
    SELECT disposition_doc_id FROM inspection WHERE org_id=$1 AND source_stock_line_id=ANY($2) AND status='posted'
    UNION
    SELECT leg.doc_id FROM transfer_leg x
    JOIN stock_doc_line leg ON (leg.org_id,leg.id)=(x.org_id,x.doc_line_id)
    JOIN stock_doc d ON (d.org_id,d.id)=(leg.org_id,leg.doc_id)
    LEFT JOIN posting later ON (later.org_id,later.doc_id)=(leg.org_id,leg.doc_id)
    JOIN posting orig ON orig.org_id=x.org_id AND orig.id=$3
    WHERE x.org_id=$1 AND d.status<>'cancelled' AND (x.dispatch_line_id=ANY($2)
        OR ((later.posted_at,later.id)>(orig.posted_at,orig.id) AND EXISTS (
            SELECT FROM transfer_leg src WHERE src.org_id=x.org_id AND src.doc_line_id=ANY($2)
                AND src.dispatch_line_id=x.dispatch_line_id)))
        AND NOT EXISTS (SELECT FROM reversal_source r WHERE (r.org_id,r.original_line_id)=(x.org_id,x.doc_line_id)
                        AND r.effective_posting_id IS NOT NULL)
    UNION
    SELECT later.doc_id FROM stock_entry e JOIN stock_doc orig ON (orig.org_id,orig.id)=(e.org_id,e.doc_id) AND orig.kind='opening'
    JOIN stock_entry later ON (later.org_id,later.bucket_id)=(e.org_id,e.bucket_id)
    JOIN stock_doc d ON (d.org_id,d.id)=(later.org_id,later.doc_id)
    WHERE e.org_id=$1 AND e.posting_id=$3 AND later.posted_at>=e.posted_at AND later.delta_qty<0 AND d.kind<>'reversal'
        AND NOT EXISTS(SELECT FROM reversal_source r WHERE (r.org_id,r.original_line_id)=(later.org_id,later.doc_line_id)
                       AND r.effective_posting_id IS NOT NULL)
), blockers AS (
    SELECT d.kind,d.id,d.doc_no,NOT EXISTS (
        SELECT FROM reversal_original_scope l WHERE (l.org_id,l.doc_id)=(d.org_id,d.id)
        AND NOT EXISTS(SELECT FROM warehouse_grant g WHERE (g.org_id,g.warehouse_id,g.member_id)=(l.org_id,l.warehouse_id,$4))
    ) AS visible
    FROM dependent_docs b JOIN stock_doc d ON d.org_id=$1 AND d.id=b.doc_id
    UNION
    SELECT 'recall_disposition',r.id,NULL,EXISTS (SELECT FROM warehouse_grant g
        WHERE (g.org_id,g.warehouse_id,g.member_id)=(s.org_id,s.warehouse_id,$4))
    FROM recall_disposition r JOIN stock_doc_line s ON (s.org_id,s.id)=(r.org_id,r.shipment_line_id)
    WHERE r.org_id=$1 AND ((r.shipment_line_id=ANY($2) AND r.kind='destroyed') OR r.return_line_id=ANY($2))
    UNION
    SELECT d.kind,d.id,d.doc_no,NOT EXISTS (
        SELECT FROM transfer_line route JOIN stock_doc_line l ON (l.org_id,l.id)=(route.org_id,route.dispatch_line_id)
        WHERE (l.org_id,l.doc_id)=(d.org_id,d.id) AND EXISTS (
            SELECT FROM unnest(ARRAY[route.source_warehouse_id,route.destination_warehouse_id]) w(id)
            WHERE NOT EXISTS(SELECT FROM warehouse_grant g WHERE (g.org_id,g.warehouse_id,g.member_id)=(d.org_id,w.id,$4))))
    FROM stock_entry e JOIN stock_entry leg ON (leg.org_id,leg.bucket_id)=(e.org_id,e.bucket_id)
    JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(leg.org_id,leg.doc_line_id)
    JOIN stock_doc d ON (d.org_id,d.id)=(leg.org_id,leg.doc_id)
    WHERE e.org_id=$1 AND e.posting_id=$3 AND e.delta_qty>0 AND leg.delta_qty<0 AND leg.posted_at>=e.posted_at
      AND NOT EXISTS (SELECT FROM reversal_source r WHERE (r.org_id,r.original_line_id)=(leg.org_id,leg.doc_line_id)
                      AND r.effective_posting_id IS NOT NULL)
)
SELECT jsonb_build_object('blocking_refs',coalesce(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
    'kind',kind,'id',id,'doc_no',doc_no)) ORDER BY kind,id) FILTER (WHERE visible),'[]'::jsonb),
    'coverage',CASE WHEN bool_and(visible) THEN 'full' ELSE 'partial' END)
FROM blockers HAVING count(*)>0
