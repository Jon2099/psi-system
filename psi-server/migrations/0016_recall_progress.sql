CREATE TRIGGER recall_disposition_append_only BEFORE UPDATE OR DELETE ON recall_disposition
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE VIEW effective_sales_return AS
SELECT r.org_id,r.original_line_id,r.doc_line_id,r.warehouse_id,r.lot_id,t.base_qty
FROM return_source r JOIN trade_line t ON (t.org_id,t.doc_line_id)=(r.org_id,r.doc_line_id)
WHERE t.sales_line_id IS NOT NULL AND NOT EXISTS (
    SELECT FROM reversal_source x WHERE x.org_id=r.org_id AND x.original_line_id=r.doc_line_id AND x.effective_posting_id IS NOT NULL
);

CREATE VIEW recall_shipment_progress AS
SELECT l.org_id,l.id,l.lot_id,l.warehouse_id,o.id AS order_id,o.partner_id,o.partner_name,l.base_qty,
    r.qty::qty AS returned_qty,d.qty::qty AS destroyed_qty,(l.base_qty-r.qty-d.qty)::qty AS outstanding_qty
FROM stock_doc_line l JOIN shipment_source ss ON (ss.org_id,ss.doc_line_id)=(l.org_id,l.id)
JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
JOIN sales_order_line sl ON (sl.org_id,sl.id)=(t.org_id,t.sales_line_id)
JOIN sales_order o ON (o.org_id,o.id)=(sl.org_id,sl.order_id)
CROSS JOIN LATERAL (SELECT coalesce(sum(base_qty),0) AS qty FROM effective_sales_return
    WHERE org_id=l.org_id AND original_line_id=l.id) r
CROSS JOIN LATERAL (SELECT coalesce(sum(quantity),0) AS qty FROM recall_disposition
    WHERE org_id=l.org_id AND shipment_line_id=l.id AND kind='destroyed') d
WHERE l.tracking_mode='lot' AND NOT EXISTS (
    SELECT FROM reversal_source x WHERE x.org_id=l.org_id AND x.original_line_id=l.id AND x.effective_posting_id IS NOT NULL
);
