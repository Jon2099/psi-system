WITH observed AS (
    SELECT * FROM jsonb_to_recordset($3) AS x(id uuid, warehouse_id uuid, scope_warehouse_id uuid,
        lot_id uuid, sku_id uuid, expires_on date, business_date date, warning_days integer, on_hand text)
), changed AS (
    INSERT INTO alert AS a(org_id,id,kind,severity,subject_type,subject_id,dedup_key,business_date,status,
        first_seen_at,last_seen_at,payload,scope_warehouse_id,last_scan_id)
    SELECT $1,id,'expiry',CASE WHEN expires_on<business_date THEN 'critical' ELSE 'warning' END,'lot',lot_id,
        concat_ws(':','expiry',warehouse_id,lot_id,warning_days),business_date,'open',$4,$4,
        jsonb_build_object('warehouse_id',warehouse_id,'lot_id',lot_id,'sku_id',sku_id,'expires_on',expires_on,
            'remaining_days',expires_on-business_date,'warning_days',warning_days,'on_hand',on_hand),
        scope_warehouse_id,$2 FROM observed
    ON CONFLICT(org_id,dedup_key,business_date) DO UPDATE SET
        last_seen_at=greatest(a.last_seen_at,excluded.last_seen_at),payload=excluded.payload,
        occurrences=a.occurrences+1,last_scan_id=excluded.last_scan_id,scope_warehouse_id=excluded.scope_warehouse_id,
        status=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN 'open' ELSE a.status END,
        acked_at=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN NULL ELSE a.acked_at END,
        acked_by=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN NULL ELSE a.acked_by END,
        resolved_at=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN NULL ELSE a.resolved_at END,
        resolved_by=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN NULL ELSE a.resolved_by END,
        resolution=CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN NULL ELSE a.resolution END,
        version=a.version+CASE WHEN a.status='resolved' AND a.last_scan_id IS NULL THEN 1 ELSE 0 END
    RETURNING org_id,id,status,scope_warehouse_id,kind,severity,business_date,payload
),
eligible AS (
SELECT c.*,m.id AS member_id FROM changed c
JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(c.org_id,c.scope_warehouse_id)
JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id) AND m.enabled
WHERE c.status='open' AND EXISTS(SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id) AND r.role_code=ANY($5))
)
INSERT INTO alert_delivery AS d(org_id,alert_id,channel,target_ref,status,member_id,route_hash,notice)
SELECT org_id,id,'in_app',member_id::text,'pending',NULL::uuid,NULL::text,NULL::jsonb FROM eligible
UNION ALL
SELECT e.org_id,e.id,r.channel,r.target_ref,'pending',e.member_id,r.route_hash,
    CASE WHEN r.channel='email' THEN jsonb_build_object(
        'subject',CASE WHEN e.severity='critical' THEN '库存批次已过期' ELSE '库存批次临期提醒' END,
        'text',format('仓库 %s 的批次 %s 到期日为 %s。业务日 %s，剩余 %s 天，结存 %s。告警编号 %s。',
            e.payload->>'warehouse_id',e.payload->>'lot_id',e.payload->>'expires_on',e.business_date,
            e.payload->>'remaining_days',e.payload->>'on_hand',e.id))
    ELSE jsonb_build_object('type','ExpiryAlert.v1','org_id',e.org_id,'alert_id',e.id,'kind',e.kind,
        'severity',e.severity,'business_date',e.business_date,'payload',e.payload) END
FROM eligible e JOIN jsonb_to_recordset($6) r(org_id uuid,member_id uuid,channel text,target_ref text,route_hash text)
    USING(org_id,member_id)
ON CONFLICT(org_id,alert_id,channel,target_ref) DO UPDATE SET
    member_id=excluded.member_id,route_hash=excluded.route_hash,notice=excluded.notice,
    status=CASE WHEN d.attempts=0 THEN 'pending' ELSE 'review' END,
    uncertain=d.attempts>0,last_error=CASE WHEN d.attempts>0 THEN 'LEGACY_ATTEMPT' END
WHERE d.channel<>'in_app' AND d.notice IS NULL AND d.status IN ('pending','failed','review')
