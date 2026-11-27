SELECT statement_timestamp() AS read_at,m.id AS member_id,m.issuer,m.subject,m.enabled,m.cost_access,m.version,
       ARRAY(SELECT c.capability FROM member_capability c WHERE c.org_id=m.org_id AND c.member_id=m.id ORDER BY c.capability) AS direct_capabilities,
       ARRAY(SELECT r.role_code FROM member_role r WHERE r.org_id=m.org_id AND r.member_id=m.id ORDER BY r.role_code) AS roles,
       EXISTS(SELECT FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
              WHERE g.org_id=m.org_id AND g.member_id=m.id AND w.system_managed) AS has_system_grant,
       ARRAY(SELECT g.warehouse_id FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
             WHERE g.org_id=m.org_id AND g.member_id=m.id AND NOT w.enabled AND NOT w.system_managed ORDER BY g.warehouse_id) AS disabled_warehouses,
       ARRAY(SELECT g.warehouse_id FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
             WHERE g.org_id=m.org_id AND g.member_id=m.id AND NOT w.system_managed ORDER BY g.warehouse_id) AS warehouse_ids
FROM member m WHERE m.org_id=$1 AND ($2::uuid IS NULL OR m.id=$2)
    AND ($3::boolean IS NULL OR m.enabled=$3)
    AND ($4::text IS NULL OR EXISTS(SELECT FROM member_role r WHERE r.org_id=m.org_id AND r.member_id=m.id AND r.role_code=$4))
    AND ($5::uuid IS NULL OR m.id>$5)
ORDER BY m.id LIMIT $6
