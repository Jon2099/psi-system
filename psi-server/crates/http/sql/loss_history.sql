SELECT jsonb_strip_nulls(jsonb_build_object('version',h.doc_version,'action',h.action,'from_status',h.from_status,'to_status',h.to_status,
    'actor_id',h.actor_id,'occurred_at',h.occurred_at,'reason',CASE WHEN h.reviewed_content IS NOT NULL THEN h.reason END,'reviewed_content',h.reviewed_content))
FROM stock_doc_approval_history h
WHERE h.org_id=$1 AND h.doc_id=$3 AND NOT EXISTS(
    SELECT FROM jsonb_array_elements(h.reviewed_content->'lines') l WHERE NOT EXISTS(
        SELECT FROM warehouse_grant g WHERE g.org_id=h.org_id AND g.member_id=$2 AND g.warehouse_id=coalesce((SELECT t.destination_warehouse_id FROM transfer_line t WHERE t.org_id=h.org_id AND t.transit_warehouse_id=(l->>'warehouse_id')::uuid),(l->>'warehouse_id')::uuid)))
ORDER BY h.doc_version
