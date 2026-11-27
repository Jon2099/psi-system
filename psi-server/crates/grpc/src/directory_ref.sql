SELECT t.issuer, t.subject
FROM member_directory_ref ref
JOIN member c ON (c.org_id,c.id,c.version)=(ref.org_id,ref.caller_id,ref.caller_version)
JOIN member t ON (t.org_id,t.id,t.version)=(ref.org_id,ref.target_id,ref.target_version)
WHERE ref.token_hash=$1 AND ref.org_id=$2 AND c.issuer=$3 AND c.subject=$4
  AND ref.expires_at > clock_timestamp() AND c.enabled AND t.enabled
  AND EXISTS (SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(c.org_id,c.id) AND r.role_code='enterprise_admin')
  AND NOT EXISTS (
      SELECT FROM warehouse_grant g JOIN warehouse w ON (w.org_id,w.id)=(g.org_id,g.warehouse_id)
      WHERE (g.org_id,g.member_id)=(t.org_id,t.id) AND (w.system_managed OR NOT EXISTS (
          SELECT FROM warehouse_grant cg WHERE (cg.org_id,cg.member_id,cg.warehouse_id)=(c.org_id,c.id,g.warehouse_id)
      ))
  )
