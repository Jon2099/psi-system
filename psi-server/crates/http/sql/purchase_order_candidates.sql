SELECT jsonb_build_object('id', o.id, 'doc_no', o.doc_no, 'business_date', o.business_date)
FROM purchase_order o
WHERE o.org_id = $1 AND o.status IN ('confirmed', 'closed')
  AND ($3::text IS NULL OR o.doc_no = $3)
  AND EXISTS (
      SELECT 1 FROM purchase_order_line l
      JOIN warehouse_grant g ON g.org_id = l.org_id AND g.warehouse_id = l.warehouse_id
      WHERE l.org_id = o.org_id AND l.order_id = o.id AND g.member_id = $2
  )
ORDER BY o.id DESC
LIMIT 11
