SELECT d.id,jsonb_build_object(
    'kind',d.kind,'doc_no',d.doc_no,'status',d.status,'business_date',d.business_date,'version',d.version,'posting_id',p.id,
    'created_by',d.created_by,'approved_by',d.approved_by,'coverage',CASE WHEN v.complete THEN 'full' ELSE 'partial' END,
    'allowed_actions',CASE WHEN NOT v.complete OR NOT v.active THEN '[]'::jsonb ELSE to_jsonb(array_remove(ARRAY[
        CASE WHEN roles.operator AND d.status='draft' AND NOT v.transit THEN 'loss.edit' END,
        CASE WHEN roles.operator AND d.status='draft' AND v.ready THEN 'loss.submit' END,
        CASE WHEN roles.supervisor AND d.created_by<>$2 AND d.last_edited_by IS DISTINCT FROM $2 AND d.status='submitted' AND verified.current THEN 'loss.approve' END,
        CASE WHEN roles.supervisor AND d.created_by<>$2 AND d.last_edited_by IS DISTINCT FROM $2 AND d.status='submitted' THEN 'loss.reject' END,
        CASE WHEN (roles.supervisor OR roles.operator) AND d.status IN ('submitted','approved') THEN 'loss.withdraw_approval' END,
        CASE WHEN roles.operator AND d.status IN ('draft','submitted','approved') THEN 'loss.cancel' END,
        CASE WHEN roles.operator AND d.status='approved' AND verified.current THEN 'loss.post' END
    ],NULL)) END
) AS summary
FROM stock_doc d CROSS JOIN LATERAL (
    SELECT bool_and(g.member_id IS NOT NULL) AS complete,bool_and(w.enabled AND NOT w.system_managed) AS active,bool_or(scope.dispatch_line_id IS NOT NULL) AS transit,
        bool_or(g.member_id IS NOT NULL AND ($4::uuid IS NULL OR scope.warehouse_id=$4)) AS matches,
        bool_and(l.loss_bucket_id IS NOT NULL AND l.responsible_member_id IS NOT NULL AND l.loss_reason_code IS NOT NULL
                 AND nullif(btrim(l.reason),'') IS NOT NULL AND nullif(btrim(l.evidence_ref),'') IS NOT NULL) AS ready
    FROM stock_doc_line l JOIN loss_line_scope scope ON (scope.org_id,scope.line_id)=(l.org_id,l.id) JOIN warehouse w ON (w.org_id,w.id)=(scope.org_id,scope.warehouse_id)
    LEFT JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(scope.org_id,scope.warehouse_id) AND g.member_id=$2
    WHERE l.org_id=d.org_id AND l.doc_id=d.id
) v CROSS JOIN LATERAL (
    SELECT bool_or(role_code='warehouse_operator') AS operator,bool_or(role_code='warehouse_supervisor') AS supervisor
    FROM member_role WHERE org_id=d.org_id AND member_id=$2
) roles CROSS JOIN LATERAL (
    SELECT EXISTS(SELECT FROM stock_doc_approval_history h WHERE h.org_id=d.org_id AND h.doc_id=d.id AND h.doc_version=d.version
        AND h.action=CASE d.status WHEN 'submitted' THEN 'submit' WHEN 'approved' THEN 'approve' END
        AND h.reviewed_content=loss_review_content(d.org_id,d.id)) AS current
) verified
LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
WHERE d.org_id=$1 AND d.kind=$10 AND v.matches AND ($3::text IS NULL OR d.status=$3) AND $5::uuid IS NULL
    AND ($6::uuid IS NULL OR d.id>$6) AND ($7::uuid IS NULL OR d.id=$7) AND ($9::text IS NULL OR d.doc_no=$9)
ORDER BY d.id LIMIT $8
