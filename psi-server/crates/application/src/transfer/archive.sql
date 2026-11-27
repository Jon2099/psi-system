SELECT t.org_id,w.id FROM warehouse w JOIN transfer_line t ON (t.org_id,t.transit_warehouse_id)=(w.org_id,w.id)
JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
WHERE w.system_managed AND w.enabled AND (d.status='cancelled' OR (d.status='posted' AND (t.dispatched=t.received+t.sent_back+t.lost OR EXISTS(SELECT FROM reversal_source r
        WHERE (r.org_id,r.original_line_id)=(t.org_id,t.dispatch_line_id) AND r.effective_posting_id IS NOT NULL))))
    AND NOT EXISTS(SELECT FROM stock_balance b WHERE (b.org_id,b.warehouse_id)=(w.org_id,w.id) AND (b.on_hand<>0 OR b.value<>0))
    AND NOT EXISTS(SELECT FROM reversal_source r JOIN stock_doc correction ON (correction.org_id,correction.id)=(r.org_id,r.doc_id)
        WHERE r.org_id=t.org_id AND correction.status IN ('draft','submitted','approved') AND (r.original_line_id=l.id OR EXISTS(
            SELECT FROM transfer_leg x WHERE x.org_id=t.org_id AND x.dispatch_line_id=l.id AND x.doc_line_id=r.original_line_id)))
    AND NOT EXISTS(SELECT FROM transfer_leg x JOIN stock_doc_line z ON (z.org_id,z.id)=(x.org_id,x.doc_line_id)
        JOIN stock_doc h ON (h.org_id,h.id)=(z.org_id,z.doc_id) WHERE (x.org_id,x.dispatch_line_id)=(t.org_id,t.dispatch_line_id)
        AND h.status IN ('draft','submitted','approved'))
ORDER BY t.org_id,w.id LIMIT 1 FOR UPDATE OF t,w SKIP LOCKED
