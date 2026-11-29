SELECT o.id, o.doc_no, o.status, o.version, o.partner_id, o.partner_name, o.business_date, o.due_on,
       CASE WHEN visible.complete AND o.status IN ('confirmed','closed') THEN visible.progress END AS fulfillment_status,
       visible.can_cancel,visible.can_close,
       visible.has_closed AND EXISTS(SELECT FROM member_role WHERE org_id=o.org_id AND member_id=$2 AND role_code='warehouse_supervisor') AS can_reopen,
       visible.complete, visible.active,false AS can_allocate,
       EXISTS (SELECT FROM member_role WHERE org_id = o.org_id AND member_id = $2 AND role_code = 'purchaser') AS can_edit,
       COALESCE((
           SELECT jsonb_agg(ref ORDER BY doc_id)
           FROM (
               SELECT d.id AS doc_id, jsonb_strip_nulls(jsonb_build_object(
                   'kind', d.kind, 'id', d.id, 'posting_id', p.id,
                   'doc_no', CASE WHEN $8::uuid IS NOT NULL THEN d.doc_no END,
                   'status', CASE WHEN $8::uuid IS NOT NULL THEN d.status END,
                   'business_date', CASE WHEN $8::uuid IS NOT NULL THEN d.business_date END,
                   'quantities', CASE WHEN $8::uuid IS NOT NULL THEN jsonb_agg(jsonb_build_object(
                       'warehouse_id', lines.warehouse_id, 'sku_description', lines.sku_description,
                       'base_unit', lines.base_unit, 'quantity', lines.quantity::text
                   ) ORDER BY lines.warehouse_id,lines.sku_description,lines.sku_id) END
               )) AS ref
               FROM (
                   SELECT l.doc_id, l.warehouse_id, l.sku_id, l.sku_description,
                          s.base_unit, sum(l.base_qty) AS quantity
                   FROM (
                       SELECT rs.doc_line_id, NULL::uuid AS warehouse_id
                       FROM purchase_order_line ol
                       JOIN receipt_source rs ON (rs.org_id,rs.purchase_line_id)=(ol.org_id,ol.id)
                       WHERE ol.org_id=o.org_id AND ol.order_id=o.id
                       UNION ALL
                       SELECT ret.doc_line_id, ret.warehouse_id
                       FROM purchase_order_line ol
                       JOIN trade_line orig ON (orig.org_id,orig.purchase_line_id)=(ol.org_id,ol.id)
                       JOIN return_source ret ON (ret.org_id,ret.original_line_id)=(orig.org_id,orig.doc_line_id)
                       WHERE ol.org_id=o.org_id AND ol.order_id=o.id
                   ) related
                   JOIN stock_doc_line l ON l.org_id=o.org_id AND l.id=related.doc_line_id
                     AND (related.warehouse_id IS NULL OR related.warehouse_id=l.warehouse_id)
                   JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(l.org_id,l.warehouse_id) AND g.member_id=$2
                   JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
                   GROUP BY l.doc_id,l.warehouse_id,l.sku_id,l.sku_description,s.base_unit
               ) lines
               JOIN stock_doc d ON d.org_id=o.org_id AND d.id=lines.doc_id
               LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
               GROUP BY d.id,d.kind,d.doc_no,d.status,d.business_date,p.id
           ) refs
       ), '[]') AS source_refs
FROM purchase_order o
CROSS JOIN LATERAL (
    SELECT CASE WHEN bool_and(l.received=l.ordered) THEN 'fulfilled'
                WHEN bool_and(l.received+l.closed=l.ordered) THEN 'remainder_closed'
                WHEN bool_or(l.received>0) THEN 'partially_fulfilled' ELSE 'pending' END AS progress,
           bool_and(g.member_id IS NOT NULL) AS complete,
           bool_and(w.enabled) AS active,
           bool_and(l.received=0) AS can_cancel,
           bool_or(g.member_id IS NOT NULL AND w.enabled AND l.ordered>l.received+l.closed) AS can_close,
           bool_or(g.member_id IS NOT NULL AND w.enabled AND l.closed>0) AS has_closed,
           bool_or(g.member_id IS NOT NULL AND ($3::uuid IS NULL OR l.warehouse_id = $3)) AS matches
    FROM purchase_order_line l
    JOIN warehouse w ON (w.org_id, w.id) = (l.org_id, l.warehouse_id) AND NOT w.system_managed
    LEFT JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
    WHERE l.org_id = o.org_id AND l.order_id = o.id
) visible
WHERE o.org_id = $1 AND visible.matches
  AND ($4::text IS NULL OR o.status = $4)
  AND ($5::uuid IS NULL OR o.partner_id = $5)
  AND ($6::text IS NULL OR o.doc_no = $6)
  AND ($7::uuid IS NULL OR o.id > $7)
  AND ($8::uuid IS NULL OR o.id = $8)
ORDER BY o.id
LIMIT $9
