SELECT o.posting_id,o.line_id,o.doc_id,o.order_line_id,o.entry_type,c.partner_id,c.currency,o.due_on,c.amount_minor,o.cost_minor,
    orig.line_id AS original_line_id,o.id AS finance_entry_id,'booked' AS finance_status,c.book,c.side AS direction
FROM open_item o JOIN clearing_item c USING(org_id,id)
LEFT JOIN open_item orig ON (orig.org_id,orig.id)=(o.org_id,o.original_item_id)
WHERE o.org_id=:'org' AND o.source_system='psi' ORDER BY o.posting_id,o.line_id;
