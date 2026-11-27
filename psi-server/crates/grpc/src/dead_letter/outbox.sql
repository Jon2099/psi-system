SELECT o.aggregate_id,o.aggregate_version,d.last_failed_at AS failed_at,d.status,
       (o.dead_at=d.last_failed_at AND o.delivered_at IS NULL AND o.lease_id IS NULL
          AND o.event_type=d.event_type AND o.payload=d.payload AND o.archived_at IS NULL
          AND o.envelope_hash=psi_event_digest(o.event_id,o.event_type,o.org_id,o.aggregate_id,o.aggregate_version,
              o.occurred_at,o.correlation_id,o.payload)) IS TRUE AS intact
FROM outbox o JOIN outbox_dead_letter d ON (d.org_id,d.event_id,d.destination)=(o.org_id,o.event_id,o.destination)
WHERE (o.org_id,o.event_id,o.destination)=($1,$2,$3) FOR UPDATE OF o,d
