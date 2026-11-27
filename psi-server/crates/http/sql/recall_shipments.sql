SELECT s.id,jsonb_strip_nulls(jsonb_build_object('lot_id',s.lot_id,'warehouse_id',s.warehouse_id,'sales_order_id',s.order_id,
    'customer_id',s.partner_id,'customer_name',s.partner_name,'shipped_qty',s.base_qty::text,
    'returned_qty',s.returned_qty::text,'destroyed_qty',s.destroyed_qty::text,'outstanding_qty',s.outstanding_qty::text,
    'contact_ref',CASE WHEN c.status='active' AND r.released_at IS NULL AND EXISTS (
        SELECT FROM member_capability cap WHERE cap.org_id=c.org_id AND cap.member_id=$2 AND cap.capability='recall.contact.read'
    ) THEN p.contact_ref END,'notified_at',n.notified_at,'notification_evidence_ref',n.evidence_ref,'outstanding_reason',n.outstanding_reason,'reviewed_outstanding',n.reviewed_outstanding::text,'closure_issue',ck.issue,'disposition',coalesce(n.disposition,'pending'))) AS detail
FROM recall_case c JOIN recall_lot r ON (r.org_id,r.case_id)=(c.org_id,c.id)
JOIN recall_case_shipment s ON (s.org_id,s.case_id,s.lot_id)=(r.org_id,r.case_id,r.lot_id)
JOIN recall_shipment_check ck ON (ck.org_id,ck.case_id,ck.shipment_line_id)=(s.org_id,s.case_id,s.id)
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(s.org_id,s.warehouse_id) AND g.member_id=$2
JOIN partner p ON (p.org_id,p.id)=(s.org_id,s.partner_id)
LEFT JOIN recall_contact n ON (n.org_id,n.case_id,n.shipment_line_id)=(c.org_id,c.id,s.id)
WHERE c.org_id=$1 AND c.id=$3 AND ($4::uuid IS NULL OR s.id>$4)
ORDER BY s.id LIMIT $5
