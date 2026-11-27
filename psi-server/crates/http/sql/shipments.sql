SELECT d.id, jsonb_build_object(
    'shipment_id',d.id,'business_date',d.business_date,'occurred_at',d.occurred_at,'partner_id',d.partner_id,
    'kind', d.kind, 'doc_no', d.doc_no, 'status', d.status, 'version', d.version,
    'coverage', CASE WHEN v.complete THEN 'full' ELSE 'partial' END,
    'posting_id', p.id, 'finance_status', t.finance_status,
    'source_refs', v.sources,
    'allowed_actions', CASE WHEN d.status = 'draft' AND v.complete AND v.active AND EXISTS (
        SELECT FROM member_role WHERE org_id = d.org_id AND member_id = $2 AND role_code = 'warehouse_operator'
    ) THEN '["shipment.post"]'::jsonb ELSE '[]'::jsonb END
) AS summary
FROM stock_doc d
CROSS JOIN LATERAL (
    SELECT bool_and(g.member_id IS NOT NULL) AS complete, bool_and(w.enabled) AS active,
           bool_or(g.member_id IS NOT NULL AND ($4::uuid IS NULL OR l.warehouse_id = $4)
                   AND ($5::uuid IS NULL OR ol.order_id = $5 OR ol.id = $5 OR a.id = $5)) AS matches,
           jsonb_agg(DISTINCT jsonb_build_object('kind', 'sales_order', 'id', ol.order_id)
                     ORDER BY jsonb_build_object('kind', 'sales_order', 'id', ol.order_id))
               FILTER (WHERE g.member_id IS NOT NULL) AS sources
    FROM stock_doc_line l JOIN shipment_source r ON (r.org_id, r.doc_line_id) = (l.org_id, l.id)
    JOIN reservation a ON (a.org_id,a.id)=(r.org_id,r.reservation_id)
    JOIN sales_order_line ol ON (ol.org_id, ol.id) = (a.org_id, a.sales_line_id)
    JOIN warehouse w ON (w.org_id, w.id) = (l.org_id, l.warehouse_id)
    LEFT JOIN warehouse_grant g ON (g.org_id, g.warehouse_id) = (l.org_id, l.warehouse_id) AND g.member_id = $2
    WHERE l.org_id = d.org_id AND l.doc_id = d.id
) v
LEFT JOIN posting p ON (p.org_id, p.doc_id) = (d.org_id, d.id)
LEFT JOIN trade_posting t ON (t.org_id, t.posting_id) = (p.org_id, p.id)
WHERE d.org_id = $1 AND d.kind = $10 AND v.matches
  AND ($3::text IS NULL OR d.status = $3)
  AND ($6::uuid IS NULL OR d.id > $6) AND ($7::uuid IS NULL OR d.id = $7)
  AND ($9::text IS NULL OR d.doc_no=$9)
ORDER BY d.id
LIMIT $8
