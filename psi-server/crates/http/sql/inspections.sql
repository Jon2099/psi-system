SELECT i.id, jsonb_build_object(
    'kind','inspection','doc_no','IN-'||i.id,'status',i.status,'version',i.version,'coverage','full',
    'source_refs',jsonb_build_array(jsonb_build_object('kind',d.kind,'id',d.id)),
    'allowed_actions',to_jsonb(array_remove(ARRAY[
        CASE WHEN permit.enabled AND r.inspector AND i.inspector_id=$2 THEN 'inspection.edit' END,
        CASE WHEN permit.enabled AND r.supervisor AND i.inspector_id<>$2 AND permit.high_risk AND permit.release
             AND nullif(btrim(i.evidence_ref),'') IS NOT NULL AND NOT permit.approved THEN 'inspection.approve' END,
        CASE WHEN permit.enabled AND r.inspector AND (i.qualified_qty=0 OR permit.release)
             AND (NOT permit.high_risk OR permit.approved) THEN 'inspection.post' END],NULL))
    ) || CASE WHEN $7::uuid IS NULL THEN '{}'::jsonb ELSE jsonb_strip_nulls(jsonb_build_object(
        'warehouse_id',w.id,'source_stock_line_id',l.id,'sku_id',l.sku_id,'tracking_mode',l.tracking_mode,
        'lot_id',CASE WHEN l.tracking_mode='lot' THEN lot.id END,
        'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,
        'inspected_at',i.inspected_at,'inspector_id',i.inspector_id,'result',i.result,
        'qualified_qty',i.qualified_qty::text,'quarantined_qty',i.quarantined_qty::text,
        'reviewed_by',i.reviewed_by,'reviewed_at',i.reviewed_at,'reviewed_version',i.reviewed_version,
        'measured_temp',i.measured_temp::text,'temperature_unit',i.temperature_unit,'evidence_ref',i.evidence_ref,
        'posting_id',p.id,'disposition_doc_id',i.disposition_doc_id,'lines',coalesce((
             SELECT jsonb_agg(jsonb_build_object('doc_line_id',x.id,'base_qty',x.base_qty::text,'outcome',f.outcome) ORDER BY x.line_no)
             FROM inspection_disposition f JOIN stock_doc_line x ON (x.org_id,x.id)=(f.org_id,f.doc_line_id)
             WHERE f.org_id=i.org_id AND f.inspection_id=i.id),'[]'::jsonb))) END AS summary
FROM inspection i JOIN stock_doc_line l ON (l.org_id,l.id)=(i.org_id,i.source_stock_line_id)
JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,l.warehouse_id)
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.id) AND g.member_id=$2
JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id)
LEFT JOIN posting p ON (p.org_id,p.doc_id)=(i.org_id,i.disposition_doc_id)
CROSS JOIN LATERAL (SELECT bool_or(role_code='quality_inspector') AS inspector,
    bool_or(role_code='quality_supervisor') AS supervisor FROM member_role WHERE org_id=i.org_id AND member_id=$2) r
CROSS JOIN LATERAL (SELECT w.enabled AND i.status='draft' AS enabled,s.expiry_required AND i.qualified_qty>0 AS high_risk,
    coalesce(i.reviewed_version=i.version AND i.reviewed_dates_at=lot.verified_at,false) AS approved,
    w.kind<>'quarantine' AND lot.recall_status='clear' AND (NOT s.expiry_required OR (lot.verified_at IS NOT NULL
    AND lot.expires_on-(now() AT TIME ZONE w.timezone)::date>=s.min_receipt_days)) AS release) permit
WHERE i.org_id=$1 AND ($3::text IS NULL OR i.status=$3) AND ($4::uuid IS NULL OR w.id=$4)
  AND ($5::uuid IS NULL OR (l.tracking_mode='lot' AND lot.id=$5)) AND ($6::uuid IS NULL OR i.id>$6)
  AND ($7::uuid IS NULL OR i.id=$7)
ORDER BY i.id LIMIT $8
