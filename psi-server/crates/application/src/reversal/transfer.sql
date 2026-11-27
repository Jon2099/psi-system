WITH totals AS (
    SELECT x.dispatch_line_id,coalesce(sum(l.base_qty) FILTER (WHERE x.action='receive'),0) AS received,
        coalesce(sum(l.base_qty) FILTER (WHERE x.action='send_back'),0) AS sent_back,
        coalesce(sum(l.base_qty) FILTER (WHERE x.action='loss'),0) AS lost
    FROM transfer_leg x JOIN stock_doc_line l ON (l.org_id,l.id)=(x.org_id,x.doc_line_id)
    WHERE x.org_id=$1 AND x.doc_line_id=ANY($2) GROUP BY x.dispatch_line_id
)
UPDATE transfer_line t SET received=t.received-v.received,sent_back=t.sent_back-v.sent_back,lost=t.lost-v.lost,
    version=t.version+1
FROM totals v WHERE t.org_id=$1 AND t.dispatch_line_id=v.dispatch_line_id
