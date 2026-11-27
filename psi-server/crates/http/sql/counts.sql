SELECT d.id,jsonb_strip_nulls(jsonb_build_object(
    'kind',d.kind,'doc_no',d.doc_no,'status',d.status,'business_date',d.business_date,'version',d.version,
    'posting_id',p.id,'created_by',d.created_by,'approved_by',d.approved_by,
    'coverage',CASE WHEN scope.complete THEN 'full' ELSE 'partial' END,
    'allowed_actions',to_jsonb(array_remove(ARRAY[
        CASE WHEN scope.complete AND roles.operator AND d.status='draft' AND scope.draft THEN 'count.freeze' END,
        CASE WHEN roles.operator AND d.status='draft' AND scope.frozen THEN 'count.record' END,
        CASE WHEN roles.operator AND d.status='draft' AND scope.frozen THEN 'count.discover' END,
        CASE WHEN scope.complete AND roles.operator AND d.status='draft' AND scope.frozen AND results.complete AND results.difference AND NOT results.shortfall THEN 'count.submit' END,
        CASE WHEN auth.reviewer AND d.status='submitted' AND (NOT results.estimate OR m.cost_access) THEN 'count.approve' END,
        CASE WHEN auth.reviewer AND d.status='submitted' THEN 'count.reject' END,
        CASE WHEN scope.complete AND roles.supervisor AND d.status IN ('submitted','approved') THEN 'count.withdraw_approval' END,
        CASE WHEN scope.complete AND roles.operator AND d.status='approved' THEN 'count.post' END,
        CASE WHEN auth.reviewer AND d.status='draft' AND scope.frozen AND results.complete AND NOT results.difference THEN 'count.confirm' END,
        CASE WHEN scope.complete AND roles.supervisor AND d.created_by<>$2 AND scope.not_freezer
            AND d.status IN ('draft','submitted','approved') THEN 'count.cancel' END
    ],NULL)))) AS summary
FROM stock_doc d JOIN member m ON m.org_id=d.org_id AND m.id=$2
CROSS JOIN LATERAL (
    SELECT bool_and(g.member_id IS NOT NULL) AS complete,bool_and(s.state='draft') AS draft,bool_and(s.state='frozen') AS frozen,
        bool_and(s.frozen_by IS DISTINCT FROM $2) AS not_freezer,
        bool_or(g.member_id IS NOT NULL AND ($4::uuid IS NULL OR s.warehouse_id=$4)) AS matches
    FROM count_scope s LEFT JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(s.org_id,s.warehouse_id) AND g.member_id=$2
    WHERE s.org_id=d.org_id AND s.count_doc_id=d.id
) scope CROSS JOIN LATERAL (
    SELECT bool_or(role_code='warehouse_operator') AS operator,bool_or(role_code='warehouse_supervisor') AS supervisor
    FROM member_role WHERE org_id=d.org_id AND member_id=$2
) roles CROSS JOIN LATERAL (
    SELECT scope.complete AND scope.not_freezer AND d.created_by<>$2 AND roles.supervisor
        AND NOT count_participated(d.org_id,d.id,$2) AS reviewer
) auth CROSS JOIN LATERAL (
    SELECT bool_and(CASE WHEN r.bucket_id IS NULL THEN s.empty_checked_at IS NOT NULL ELSE r.actual_qty IS NOT NULL END) AS complete,
        coalesce(bool_or(r.actual_qty<>r.book_qty),false) AS difference,
        coalesce(bool_or(r.actual_qty<b.reserved),false) AS shortfall,coalesce(bool_or(r.book_qty=0 AND r.actual_qty>0),false) AS estimate
    FROM count_scope s LEFT JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
    LEFT JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id) WHERE s.org_id=d.org_id AND s.count_doc_id=d.id
) results LEFT JOIN posting p ON (p.org_id,p.doc_id)=(d.org_id,d.id)
WHERE d.org_id=$1 AND d.kind=$10 AND scope.matches AND ($3::text IS NULL OR d.status=$3) AND $5::uuid IS NULL
    AND ($6::uuid IS NULL OR d.id>$6) AND ($7::uuid IS NULL OR d.id=$7) AND ($9::text IS NULL OR d.doc_no=$9)
ORDER BY d.id LIMIT $8
