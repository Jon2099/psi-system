WITH eligible AS (
    SELECT d.org_id,d.event_id,d.destination,d.last_failed_at,to_jsonb(d) ||
        jsonb_build_object('envelope_hash',encode(o.envelope_hash,'hex'),'delivered_at',o.delivered_at) AS evidence
    FROM outbox_dead_letter d
    JOIN outbox o ON (o.org_id,o.event_id,o.destination)=(d.org_id,d.event_id,d.destination)
    WHERE d.status='replayed' AND d.replayed_at<=now()-interval '180 days'
      AND o.delivered_at<=now()-interval '180 days' AND d.event_type=o.event_type
      AND o.envelope_hash=psi_event_digest(o.event_id,o.event_type,o.org_id,o.aggregate_id,
          o.aggregate_version,o.occurred_at,o.correlation_id,d.payload)
    ORDER BY d.replayed_at,d.org_id,d.event_id LIMIT 100 FOR UPDATE OF d SKIP LOCKED
), saved AS (
    INSERT INTO psi_archive.outbox_dead_letter(org_id,event_id,destination,failed_at,evidence,evidence_sha256)
    SELECT org_id,event_id,destination,last_failed_at,evidence,sha256(convert_to(evidence::text,'UTF8'))
    FROM eligible RETURNING org_id,event_id,destination
)
DELETE FROM outbox_dead_letter d USING saved s
WHERE (d.org_id,d.event_id,d.destination)=(s.org_id,s.event_id,s.destination)
