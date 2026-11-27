SELECT a.id,jsonb_strip_nulls(jsonb_build_object('kind',a.kind,'severity',a.severity,'status',a.status,'version',a.version,
    'scope_warehouse_id',a.scope_warehouse_id,'business_date',a.business_date,'first_seen_at',a.first_seen_at,
    'last_seen_at',a.last_seen_at,'occurrences',a.occurrences,'payload',a.payload,'acked_by',a.acked_by,'acked_at',a.acked_at,
    'resolved_by',a.resolved_by,'resolved_at',a.resolved_at,'resolution',a.resolution,'sent_at',d.sent_at)) AS detail
FROM alert a JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(a.org_id,a.scope_warehouse_id)
LEFT JOIN alert_delivery d ON (d.org_id,d.alert_id)=(a.org_id,a.id) AND d.channel='in_app' AND d.status='sent' AND d.target_ref=g.member_id::text
WHERE a.org_id=$1 AND g.member_id=$2 AND a.kind='expiry' AND ($3::uuid IS NULL OR a.id<$3)
  AND (NOT $4 OR d.alert_id IS NOT NULL)
ORDER BY a.id DESC LIMIT $5
