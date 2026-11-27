WITH lots AS (
    SELECT r.case_id,r.lot_id,r.released_at,r.released_by,
        EXISTS(SELECT FROM lot_business_warehouse w JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id)
            WHERE w.org_id=r.org_id AND w.lot_id=r.lot_id AND g.member_id=$2 AND ($4::uuid IS NULL OR w.warehouse_id=$4)) AS visible,
        NOT EXISTS(SELECT FROM lot_business_warehouse w WHERE w.org_id=r.org_id AND w.lot_id=r.lot_id
            AND (($4::uuid IS NOT NULL AND w.warehouse_id<>$4) OR NOT EXISTS(SELECT FROM warehouse_grant g
                WHERE (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id) AND g.member_id=$2))) AS complete,
        EXISTS(SELECT FROM recall_review p WHERE p.org_id=r.org_id AND p.case_id=r.case_id
            AND p.lot_id=r.lot_id AND p.kind='release' AND p.status='pending') AS release_pending
    FROM recall_lot r WHERE r.org_id=$1 AND ($7::uuid IS NULL OR r.case_id=$7) AND ($6::uuid IS NULL OR r.case_id>$6)
), scope AS (
    SELECT case_id,bool_and(visible) AS all_lots,bool_and(complete AND visible) AS complete,
        bool_or(visible AND complete AND released_at IS NULL AND NOT release_pending) AS can_release,
        array_agg(lot_id ORDER BY lot_id) FILTER(WHERE visible) AS lot_ids,
        jsonb_agg(jsonb_strip_nulls(jsonb_build_object('lot_id',lot_id,'released_at',released_at,'released_by',released_by)) ORDER BY lot_id)
            FILTER(WHERE visible) AS lots
    FROM lots GROUP BY case_id HAVING bool_or(visible AND ($5::uuid IS NULL OR lot_id=$5))
), roles AS (
    SELECT coalesce(bool_or(role_code='quality_supervisor'),false) AS supervisor,
        coalesce(bool_or(role_code IN ('quality_inspector','quality_supervisor')),false) AS quality
    FROM member_role WHERE org_id=$1 AND member_id=$2
)
SELECT c.id,jsonb_strip_nulls(jsonb_build_object('kind','recall','case_no',c.case_no,'status',c.status,'version',c.version,
    'coverage',CASE WHEN s.complete THEN 'full' ELSE 'partial' END,'activated_at',c.activated_at,'closed_at',c.closed_at,
    'lot_ids',s.lot_ids,'lots',CASE WHEN $7 IS NOT NULL THEN s.lots END,'reason',CASE WHEN $7 IS NOT NULL AND s.complete THEN c.reason END,
    'allowed_actions',to_jsonb(array_remove(ARRAY[
        CASE WHEN c.status='draft' AND s.all_lots AND roles.supervisor THEN 'recall.activate' END,
        CASE WHEN c.status='active' AND has_sales.visible AND roles.supervisor THEN 'recall.disposition' END,
        CASE WHEN c.status='active' AND has_sales.visible AND roles.quality THEN 'recall.notify' END,
        CASE WHEN c.status IN ('active','closed') AND s.can_release AND roles.quality THEN 'recall.request_release' END,
        CASE WHEN c.status='active' AND s.complete AND roles.quality AND NOT EXISTS(
            SELECT FROM recall_shipment_check WHERE org_id=c.org_id AND case_id=c.id AND issue IS NOT NULL)
            AND NOT EXISTS(SELECT FROM recall_review p WHERE p.org_id=c.org_id AND p.case_id=c.id AND p.kind='close' AND p.status='pending')
            THEN 'recall.request_close' END],NULL)))) AS detail
FROM recall_case c JOIN scope s ON c.id=s.case_id CROSS JOIN roles
CROSS JOIN LATERAL (SELECT EXISTS(SELECT FROM recall_case_shipment sh JOIN warehouse_grant g ON
    (g.org_id,g.warehouse_id)=(sh.org_id,sh.warehouse_id) WHERE sh.org_id=c.org_id AND sh.case_id=c.id AND g.member_id=$2
    AND ($4 IS NULL OR sh.warehouse_id=$4)) AS visible) has_sales
WHERE c.org_id=$1 AND ($3::text IS NULL OR c.status=$3)
ORDER BY c.id LIMIT $8
