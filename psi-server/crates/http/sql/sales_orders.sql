SELECT o.id, o.doc_no, o.status, o.version, o.partner_id, o.partner_name, o.business_date, o.due_on,
       CASE WHEN visible.complete AND o.status IN ('confirmed','closed') THEN visible.progress END AS fulfillment_status,
       visible.can_cancel,visible.can_close,
       visible.has_closed AND EXISTS(SELECT FROM member_role WHERE org_id=o.org_id AND member_id=$2 AND role_code='warehouse_supervisor') AS can_reopen,
       visible.complete, visible.active,visible.can_allocate,
       EXISTS (SELECT FROM member_role WHERE org_id = o.org_id AND member_id = $2 AND role_code = 'salesperson') AS can_edit,
       COALESCE((
           SELECT jsonb_agg(ref ORDER BY ref->>'id')
           FROM (
               SELECT DISTINCT jsonb_strip_nulls(jsonb_build_object(
                   'kind', 'shipment', 'id', l.doc_id, 'posting_id', p.id
               )) AS ref
               FROM sales_order_line ol
               JOIN reservation r ON (r.org_id,r.sales_line_id)=(ol.org_id,ol.id)
               JOIN shipment_source rs ON (rs.org_id,rs.reservation_id)=(r.org_id,r.id)
               JOIN stock_doc_line l ON (l.org_id, l.id) = (rs.org_id, rs.doc_line_id)
               JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id)
               LEFT JOIN posting p ON (p.org_id, p.doc_id) = (l.org_id, l.doc_id)
               WHERE ol.org_id = o.org_id AND ol.order_id = o.id AND g.member_id = $2
               UNION
               SELECT jsonb_strip_nulls(jsonb_build_object('kind',d.kind,'id',d.id,'posting_id',p.id))
               FROM sales_order_line ol JOIN trade_line orig ON (orig.org_id,orig.sales_line_id)=(ol.org_id,ol.id)
               JOIN return_source ret ON (ret.org_id,ret.original_line_id)=(orig.org_id,orig.doc_line_id)
               JOIN stock_doc_line l ON (l.org_id,l.id)=(ret.org_id,ret.doc_line_id)
               JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
               JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(ret.org_id,ret.warehouse_id) AND g.member_id=$2
               LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
               WHERE ol.org_id=o.org_id AND ol.order_id=o.id
           ) refs
       ), '[]') AS source_refs
FROM sales_order o
CROSS JOIN LATERAL (
    SELECT CASE WHEN bool_and(l.shipped=l.ordered) THEN 'fulfilled'
                WHEN bool_and(l.shipped+l.closed=l.ordered) THEN 'remainder_closed'
                WHEN bool_or(l.shipped>0) THEN 'partially_fulfilled' ELSE 'pending' END AS progress,
           bool_and(g.member_id IS NOT NULL) AS complete,
           bool_and(w.enabled) AS active,
           bool_and(l.shipped=0) AS can_cancel,
           bool_or(g.member_id IS NOT NULL AND w.enabled AND l.ordered>l.shipped+l.closed) AS can_close,
           bool_or(g.member_id IS NOT NULL AND w.enabled AND l.closed>0) AS has_closed,
           bool_or(g.member_id IS NOT NULL AND w.enabled AND w.kind='saleable' AND s.enabled AND
                   (l.delivery_on+8)::timestamp AT TIME ZONE w.timezone > now() AND
                   l.ordered-l.shipped-l.closed > coalesce((SELECT sum(r.allocated-r.released-r.shipped) FROM reservation r
                      WHERE r.org_id=l.org_id AND r.sales_line_id=l.id AND r.state IN ('active','pending_realloc')),0)) AS can_allocate,
           bool_or(g.member_id IS NOT NULL AND ($3::uuid IS NULL OR l.warehouse_id = $3)) AS matches
    FROM sales_order_line l
    JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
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
