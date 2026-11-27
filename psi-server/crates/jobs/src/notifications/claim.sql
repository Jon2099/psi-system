SELECT d.org_id,d.alert_id,d.channel,d.target_ref,d.status,d.attempts-d.attempts_at_review AS attempts,d.uncertain,d.notice,
       (d.member_id,d.route_hash)=(cfg.member_id,cfg.route_hash) AS route_matches,
       (cfg.window_secs>0 AND (d.first_attempt_at IS NULL OR
        clock_timestamp()+interval '10 seconds'< d.first_attempt_at + make_interval(secs=>cfg.window_secs))) AS can_replay,
       (a.status='open' AND EXISTS(
          SELECT FROM warehouse_grant g JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
          WHERE (g.org_id,g.warehouse_id,g.member_id)=(a.org_id,a.scope_warehouse_id,d.member_id) AND m.enabled
            AND EXISTS(SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id) AND r.role_code=ANY($3))
       )) AS allowed
FROM alert_delivery d JOIN alert a ON (a.org_id,a.id)=(d.org_id,d.alert_id)
JOIN jsonb_to_recordset($1) cfg(org_id uuid,target_ref text,member_id uuid,channel text,route_hash text,window_secs integer)
  ON (d.org_id,d.target_ref,d.channel)=(cfg.org_id,cfg.target_ref,cfg.channel)
WHERE d.channel=$2 AND d.status IN ('pending','failed','sending') AND d.notice IS NOT NULL
  AND d.next_attempt_at<=now() AND (d.lease_until IS NULL OR d.lease_until<=now())
ORDER BY d.next_attempt_at,d.org_id,d.alert_id,d.target_ref LIMIT 1 FOR UPDATE OF a,d SKIP LOCKED
