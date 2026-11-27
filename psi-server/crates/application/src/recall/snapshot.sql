WITH shipped AS (
    SELECT s.*,n.notified_at,n.evidence_ref,n.outstanding_reason,n.reviewed_outstanding FROM recall_case_shipment s
    LEFT JOIN recall_contact n ON (n.org_id,n.case_id,n.shipment_line_id)=(s.org_id,s.case_id,s.id)
    WHERE s.org_id=$1 AND s.case_id=$2 AND s.lot_id=ANY($3)
), returns AS (
    SELECT r.*,d.id AS evidence_id,d.evidence_ref FROM shipped s JOIN effective_sales_return r
        ON (r.org_id,r.original_line_id)=(s.org_id,s.id)
    LEFT JOIN recall_disposition d ON (d.org_id,d.return_line_id,d.shipment_line_id,d.quantity)=(r.org_id,r.doc_line_id,r.original_line_id,r.base_qty)
)
SELECT NOT EXISTS(SELECT FROM recall_shipment_check WHERE org_id=$1 AND case_id=$2 AND lot_id=ANY($3) AND issue IS NOT NULL) AS ready,
    jsonb_build_object(
    'shipments',coalesce((SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object('shipment_line_id',id,'lot_id',lot_id,
        'warehouse_id',warehouse_id,'customer_id',partner_id,'shipped_qty',base_qty::text,'returned_qty',returned_qty::text,
        'destroyed_qty',destroyed_qty::text,'outstanding_qty',outstanding_qty::text,'notified_at',notified_at AT TIME ZONE 'UTC',
        'evidence_ref',evidence_ref,'outstanding_reason',outstanding_reason,'reviewed_outstanding',reviewed_outstanding::text))
        ORDER BY id) FROM shipped),'[]'),
    'returns',coalesce((SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object('shipment_line_id',original_line_id,
        'return_line_id',doc_line_id,'quantity',base_qty::text,'evidence_id',evidence_id,'evidence_ref',evidence_ref)) ORDER BY doc_line_id) FROM returns),'[]'),
    'destroyed',coalesce((SELECT jsonb_agg(jsonb_build_object('id',d.id,'shipment_line_id',s.id,'quantity',d.quantity::text,'evidence_ref',d.evidence_ref)
        ORDER BY d.id) FROM shipped s JOIN recall_disposition d ON (d.org_id,d.shipment_line_id)=(s.org_id,s.id) AND d.kind='destroyed'),'[]'),
    'warehouse_stock',coalesce((SELECT jsonb_agg(jsonb_build_object('bucket_id',b.id,'warehouse_id',b.warehouse_id,'lot_id',b.lot_id,
        'quality',b.quality,'on_hand',b.on_hand::text,'reserved',b.reserved::text) ORDER BY b.id)
        FROM stock_balance b JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id) WHERE b.org_id=$1 AND b.lot_id=ANY($3) AND NOT w.system_managed),'[]'),
    'in_transit',coalesce((SELECT jsonb_agg(jsonb_build_object('dispatch_line_id',t.dispatch_line_id,'lot_id',t.lot_id,'source_warehouse_id',t.source_warehouse_id,
        'destination_warehouse_id',t.destination_warehouse_id,'remaining_qty',(t.dispatched-t.received-t.sent_back-t.lost)::qty::text) ORDER BY t.dispatch_line_id)
        FROM transfer_line t JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
        JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id) WHERE t.org_id=$1 AND t.lot_id=ANY($3)
        AND t.dispatched>t.received+t.sent_back+t.lost AND NOT EXISTS(SELECT FROM reversal_source x WHERE x.org_id=l.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL)),'[]')
    ) AS snapshot
