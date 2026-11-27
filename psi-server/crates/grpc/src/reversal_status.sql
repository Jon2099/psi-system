SELECT r.hold_id,r.state,
    ARRAY(SELECT t.doc_line_id FROM trade_line t WHERE (t.org_id,t.posting_id)=(r.org_id,r.original_posting_id) ORDER BY t.doc_line_id) AS originals,
    ARRAY(SELECT s.original_line_id FROM reversal_source s WHERE (s.org_id,s.doc_id)=(r.org_id,r.doc_id) ORDER BY s.original_line_id) AS requested
FROM reversal_request r JOIN stock_doc d ON (d.org_id,d.id)=(r.org_id,r.doc_id) AND d.kind='reversal'
WHERE r.org_id=$1 AND r.request_id=$2
