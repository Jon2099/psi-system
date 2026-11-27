WITH active_cases AS (
    SELECT r.case_id FROM recall_lot r
    JOIN recall_case c ON (c.org_id,c.id)=(r.org_id,r.case_id)
    WHERE r.org_id=$1 AND r.lot_id=$3 AND c.status='active' AND r.released_at IS NULL AND $6
)
SELECT ARRAY(SELECT case_id FROM active_cases ORDER BY case_id)
FROM member m
WHERE m.org_id=$1 AND m.id=$2 AND m.enabled
    AND EXISTS (SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id)
        AND r.role_code<>'enterprise_admin')
    AND EXISTS (SELECT FROM member_capability c WHERE (c.org_id,c.member_id)=(m.org_id,m.id)
        AND c.capability='trace.export')
    AND (NOT $5 OR m.cost_access)
    AND (NOT $6 OR (
        EXISTS (SELECT FROM member_capability c WHERE (c.org_id,c.member_id)=(m.org_id,m.id)
            AND c.capability='recall.contact.read')
        AND EXISTS (SELECT FROM active_cases)
    ))
    AND NOT EXISTS (
        SELECT FROM unnest($4::uuid[]) AS requested(warehouse_id)
        WHERE NOT EXISTS (
            SELECT FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
            WHERE (g.org_id,g.member_id,g.warehouse_id)=(m.org_id,m.id,requested.warehouse_id)
                AND NOT w.system_managed
        )
    )
