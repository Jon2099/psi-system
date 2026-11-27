SELECT t.posting_id,t.doc_line_id AS line_id,t.doc_id,coalesce(t.sales_line_id,t.purchase_line_id) AS order_line_id,
    h.trade_type AS entry_type,h.partner_id,h.currency,h.due_on,t.amount_minor,t.cost_minor,
    t.original_line_id,t.finance_entry_id,h.finance_status,
    CASE WHEN t.sales_line_id IS NULL THEN 'supplier' ELSE 'customer' END AS book,
    CASE WHEN h.trade_type='reversal' THEN CASE WHEN orig.kind IN ('shipment','purchase_return') THEN 'credit' ELSE 'debit' END
         WHEN h.trade_type IN ('shipment','purchase_return') THEN 'debit' ELSE 'credit' END AS direction
FROM trade_line t JOIN trade_posting h ON (h.org_id,h.posting_id)=(t.org_id,t.posting_id)
LEFT JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.original_line_id)
LEFT JOIN stock_doc orig ON (orig.org_id,orig.id)=(l.org_id,l.doc_id)
WHERE t.org_id=:'org' AND NOT (h.finance_status='needs_review' AND EXISTS (
    SELECT FROM trade_posting newer WHERE newer.org_id=h.org_id AND newer.supersedes_posting_id=h.posting_id))
ORDER BY t.posting_id,t.doc_line_id;
