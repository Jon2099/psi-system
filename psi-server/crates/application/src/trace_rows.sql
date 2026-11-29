WITH visible AS (
    SELECT w.id FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
    WHERE g.org_id=$1 AND g.member_id=$2 AND NOT w.system_managed AND ($4::uuid[] IS NULL OR w.id=ANY($4))
), access AS (
    SELECT m.cost_access AND $8 AS cost_access,$9 AND EXISTS(SELECT FROM member_capability c WHERE (c.org_id,c.member_id)=(m.org_id,m.id)
        AND c.capability='recall.contact.read') AS contacts FROM member m WHERE m.org_id=$1 AND m.id=$2
), shipped AS (
    SELECT p.* FROM recall_shipment_progress p JOIN visible v ON v.id=p.warehouse_id WHERE p.org_id=$1 AND p.lot_id=$3
), records(id,kind,detail) AS (
    SELECT b.id,'balance',jsonb_build_object('warehouse_id',b.warehouse_id,'quality',b.quality,
        'on_hand',b.on_hand::text,'reserved',b.reserved::text,'value_minor',CASE WHEN a.cost_access THEN b.value::text END)
    FROM stock_balance b JOIN visible v ON v.id=b.warehouse_id CROSS JOIN access a WHERE b.org_id=$1 AND b.lot_id=$3
    UNION ALL
    SELECT r.id,'reservation',jsonb_build_object('warehouse_id',r.warehouse_id,'bucket_id',r.bucket_id,'state',r.state,
        'order_id',o.id,'order_no',o.doc_no,'sales_line_id',l.id,'customer_id',o.partner_id,'remaining_qty',(r.allocated-r.shipped-r.released)::qty::text)
    FROM reservation r JOIN visible v ON v.id=r.warehouse_id
    JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id) JOIN sales_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
    WHERE r.org_id=$1 AND r.lot_id=$3 AND r.state IN ('active','pending_realloc')
    UNION ALL
    SELECT e.id,'movement',jsonb_build_object('doc_kind',d.kind,'doc_id',d.id,'doc_no',d.doc_no,'doc_line_id',l.id,'posting_id',e.posting_id,
        'dispatch_line_id',coalesce(t.dispatch_line_id,x.dispatch_line_id),'posted_at',e.posted_at,'warehouse_id',e.warehouse_id,'bucket_id',e.bucket_id,'quality',e.quality,'delta_qty',e.delta_qty::text,
        'dispatch_doc_no',CASE WHEN t.dispatch_line_id IS NOT NULL THEN d.doc_no ELSE dispatch_doc.doc_no END,
        'original_shipment_no',original_shipment.doc_no,
        'delta_value_minor',CASE WHEN a.cost_access THEN e.delta_value::text END,'original_line_id',r.original_line_id,
        'opening_import_id',l.opening_import_id,'opening_row_id',l.opening_row_id,'purchase_line_id',pr.purchase_line_id,
        'purchase_order_id',po.order_id,'supplier_id',CASE WHEN d.kind IN ('receipt','purchase_return') THEN d.partner_id
            WHEN d.kind='opening' THEN (opening.payload->>'supplier_id')::uuid END)
    FROM stock_entry e JOIN visible v ON v.id=e.warehouse_id CROSS JOIN access a
    JOIN stock_doc_line l ON (l.org_id,l.id)=(e.org_id,e.doc_line_id) JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
    LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,l.id)
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN stock_doc_line dispatch_line ON (dispatch_line.org_id,dispatch_line.id)=(x.org_id,x.dispatch_line_id)
    LEFT JOIN stock_doc dispatch_doc ON (dispatch_doc.org_id,dispatch_doc.id)=(dispatch_line.org_id,dispatch_line.doc_id)
    LEFT JOIN return_source r ON (r.org_id,r.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN stock_doc_line original_shipment_line ON d.kind='sales_return'
        AND (original_shipment_line.org_id,original_shipment_line.id)=(r.org_id,r.original_line_id)
        AND original_shipment_line.warehouse_id=v.id
    LEFT JOIN stock_doc original_shipment ON (original_shipment.org_id,original_shipment.id)=(original_shipment_line.org_id,original_shipment_line.doc_id)
    LEFT JOIN receipt_source pr ON (pr.org_id,pr.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN purchase_order_line po ON (po.org_id,po.id)=(pr.org_id,pr.purchase_line_id)
    LEFT JOIN opening_import_row opening ON (opening.org_id,opening.import_id,opening.id)=(l.org_id,l.opening_import_id,l.opening_row_id)
    WHERE e.org_id=$1 AND e.lot_id=$3
    UNION ALL
    SELECT s.id,'shipment',jsonb_build_object('warehouse_id',s.warehouse_id,'sales_order_id',s.order_id,'customer_id',s.partner_id,
        'sales_order_no',o.doc_no,'doc_id',shipment.id,'doc_no',shipment.doc_no,
        'customer_name',s.partner_name,'contact_ref',CASE WHEN a.contacts AND EXISTS (SELECT FROM recall_lot rl JOIN recall_case rc ON (rc.org_id,rc.id)=(rl.org_id,rl.case_id)
            JOIN recall_exposure ex ON (ex.org_id,ex.case_id,ex.lot_id)=(rl.org_id,rl.case_id,rl.lot_id)
            WHERE ex.shipment_line_id=s.id AND rl.org_id=$1 AND rl.lot_id=$3 AND rc.status='active' AND rl.released_at IS NULL) THEN partner.contact_ref END,
        'shipped_qty',s.base_qty::text,'returned_qty',s.returned_qty::text,
        'destroyed_qty',s.destroyed_qty::text,'outstanding_qty',s.outstanding_qty::text)
    FROM shipped s JOIN partner ON partner.org_id=$1 AND partner.id=s.partner_id
    JOIN sales_order o ON (o.org_id,o.id)=(s.org_id,s.order_id)
    JOIN stock_doc_line shipment_line ON (shipment_line.org_id,shipment_line.id)=(s.org_id,s.id)
    JOIN stock_doc shipment ON (shipment.org_id,shipment.id)=(shipment_line.org_id,shipment_line.doc_id)
    CROSS JOIN access a
    UNION ALL
    SELECT d.id,'disposition',jsonb_build_object('shipment_line_id',d.shipment_line_id,'customer_id',s.partner_id,
        'disposition',d.kind,'quantity',d.quantity::text,'return_line_id',d.return_line_id,'evidence_ref',d.evidence_ref,'recorded_at',d.recorded_at)
    FROM shipped s JOIN recall_disposition d ON d.org_id=$1 AND d.shipment_line_id=s.id
    WHERE d.kind='destroyed' OR EXISTS (SELECT FROM effective_sales_return r WHERE r.org_id=d.org_id AND r.doc_line_id=d.return_line_id)
    UNION ALL
    SELECT t.dispatch_line_id,'in_transit',jsonb_build_object('source_warehouse_id',src.id,'destination_warehouse_id',dest.id,
        'doc_id',l.doc_id,'doc_no',d.doc_no,'dispatched_qty',t.dispatched::text,'received_qty',t.received::text,
        'sent_back_qty',t.sent_back::text,'lost_qty',t.lost::text,'remaining_qty',(t.dispatched-t.received-t.sent_back-t.lost)::qty::text)
    FROM transfer_line t JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
    JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
    LEFT JOIN visible src ON src.id=t.source_warehouse_id LEFT JOIN visible dest ON dest.id=t.destination_warehouse_id
    WHERE t.org_id=$1 AND t.lot_id=$3 AND (src.id IS NOT NULL OR dest.id IS NOT NULL)
      AND t.dispatched>t.received+t.sent_back+t.lost AND NOT EXISTS (
        SELECT FROM reversal_source x WHERE x.org_id=t.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL)
    UNION ALL
    SELECT e.id,'transit_loss',jsonb_build_object('dispatch_line_id',t.dispatch_line_id,'doc_id',e.doc_id,'doc_line_id',e.doc_line_id,
        'doc_no',loss_doc.doc_no,'dispatch_doc_no',dispatch_doc.doc_no,
        'source_warehouse_id',src.id,'destination_warehouse_id',dst.id,'lost_qty',(-e.delta_qty)::qty::text,
        'cost_minor',CASE WHEN a.cost_access THEN (-e.delta_value)::text END)
    FROM transfer_leg x JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(x.org_id,x.dispatch_line_id)
    JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(x.org_id,x.doc_line_id) AND e.leg_no=1
    JOIN stock_doc loss_doc ON (loss_doc.org_id,loss_doc.id)=(e.org_id,e.doc_id)
    JOIN stock_doc_line dispatch_line ON (dispatch_line.org_id,dispatch_line.id)=(t.org_id,t.dispatch_line_id)
    JOIN stock_doc dispatch_doc ON (dispatch_doc.org_id,dispatch_doc.id)=(dispatch_line.org_id,dispatch_line.doc_id)
    LEFT JOIN visible src ON src.id=t.source_warehouse_id LEFT JOIN visible dst ON dst.id=t.destination_warehouse_id CROSS JOIN access a
    WHERE x.org_id=$1 AND x.lot_id=$3 AND x.action='loss' AND (src.id IS NOT NULL OR dst.id IS NOT NULL)
    UNION ALL
    SELECT c.id,'recall',jsonb_build_object('case_no',c.case_no,'status',c.status,'activated_at',c.activated_at,'released_at',r.released_at)
    FROM recall_lot r JOIN recall_case c ON (c.org_id,c.id)=(r.org_id,r.case_id)
    WHERE r.org_id=$1 AND r.lot_id=$3 AND c.status IN ('active','closed')
    UNION ALL
    SELECT c.id,'notice',jsonb_build_object('case_id',c.case_id,'shipment_line_id',s.id,'customer_id',s.partner_id,
        'contact_ref',CASE WHEN a.contacts AND rc.status='active' AND rl.released_at IS NULL THEN p.contact_ref END,
        'notified_at',c.notified_at,'disposition',c.disposition)
    FROM shipped s JOIN recall_contact c ON c.org_id=$1 AND c.lot_id=$3 AND c.shipment_line_id=s.id AND c.customer_id=s.partner_id
    JOIN recall_case rc ON (rc.org_id,rc.id)=(c.org_id,c.case_id) AND rc.status IN ('active','closed')
    JOIN recall_lot rl ON (rl.org_id,rl.case_id,rl.lot_id)=(c.org_id,c.case_id,c.lot_id)
    JOIN partner p ON (p.org_id,p.id)=(c.org_id,c.customer_id) CROSS JOIN access a
)
SELECT id,kind,jsonb_strip_nulls(detail) AS detail FROM records
WHERE ($5::uuid IS NULL OR (id,kind)>($5,$6::text))
ORDER BY id,kind LIMIT $7
