SELECT i.aggregate_id,i.aggregate_version,i.dead_at AS failed_at,i.status,
       (i.lease_id IS NULL AND i.archived_at IS NULL AND i.envelope_hash=psi_event_digest(i.event_id,i.event_type,
           i.org_id,i.aggregate_id,i.aggregate_version,i.occurred_at,i.correlation_id,i.payload)
         AND coalesce(p.applied_version,0)<i.aggregate_version) IS TRUE AS intact
FROM consumer_inbox i LEFT JOIN consumer_inbox_progress p
 ON (p.org_id,p.producer,p.aggregate_id)=(i.org_id,i.producer,i.aggregate_id)
WHERE (i.org_id,i.event_id,i.producer)=($1,$2,$3) FOR UPDATE OF i
