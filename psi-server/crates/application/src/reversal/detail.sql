SELECT jsonb_strip_nulls(jsonb_build_object('id',d.id,'doc_id',d.id,'doc_no',d.doc_no,'status',d.status,'version',d.version,
    'business_date',d.business_date,'reason',d.reason,'evidence_ref',d.evidence_ref,'original_posting_id',s.original,
    'expected_opening_version',d.opening_source_version,'original_line_ids',s.ids,'posted',p.id IS NOT NULL,'posting_id',p.id,'hold_state',r.state,'request_id',r.request_id,
    'replacement',c.proposal,'proof_status',c.proof_status,'proof_read_at',c.checked_at,
    'replacement_doc_id',c.replacement_doc_id,'replacement_posting_id',successor.posting_id,'hold_id',r.hold_id,'hold_error',r.last_error,'finance_status',t.finance_status,'created_by',d.created_by,'approved_by',d.approved_by))
FROM stock_doc d JOIN LATERAL (
    SELECT (array_agg(op.id ORDER BY l.line_no))[1] original,jsonb_agg(l.id ORDER BY l.id) ids
    FROM reversal_source s JOIN stock_doc_line l ON (l.org_id,l.id)=(s.org_id,s.original_line_id)
    JOIN posting op ON (op.org_id,op.doc_id)=(l.org_id,l.doc_id)
    JOIN reversal_original_scope scope ON (scope.org_id,scope.id)=(l.org_id,l.id)
    LEFT JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(scope.org_id,scope.warehouse_id) AND g.member_id=$2
    WHERE s.org_id=d.org_id AND s.doc_id=d.id
    HAVING count(*)>0 AND bool_and(g.member_id IS NOT NULL) AND count(DISTINCT op.id)=1
) s ON true
LEFT JOIN reversal_request r ON (r.org_id,r.doc_id)=(d.org_id,d.id)
LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
LEFT JOIN trade_posting t ON (t.org_id,t.posting_id)=(p.org_id,p.id)
LEFT JOIN rejected_trade_correction c ON (c.org_id,c.doc_id)=(d.org_id,d.id)
LEFT JOIN trade_posting successor ON (successor.org_id,successor.doc_id)=(c.org_id,c.replacement_doc_id)
WHERE NOT EXISTS(SELECT FROM unnest(c.warehouses) w(id) WHERE NOT EXISTS(SELECT FROM warehouse_grant g
    WHERE (g.org_id,g.member_id,g.warehouse_id)=(d.org_id,$2,w.id)))
AND d.org_id=$1 AND d.id=$3 AND d.kind='reversal'
