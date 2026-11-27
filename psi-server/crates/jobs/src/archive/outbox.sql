WITH candidates AS (
    SELECT org_id,event_id,payload,envelope_hash FROM outbox
    WHERE delivered_at<now()-interval '90 days' AND archived_at IS NULL
        AND envelope_hash=psi_event_digest(event_id,event_type,org_id,aggregate_id,aggregate_version,occurred_at,correlation_id,payload)
    ORDER BY delivered_at,event_id LIMIT 200 FOR UPDATE SKIP LOCKED
), saved AS (
    INSERT INTO psi_archive.outbox(org_id,event_id,payload,envelope_hash)
    SELECT org_id,event_id,payload,envelope_hash FROM candidates RETURNING org_id,event_id,archived_at,envelope_hash,payload
)
UPDATE outbox o SET payload=NULL,archived_at=s.archived_at,
    archive_ref='psi_archive.outbox/'||s.org_id||'/'||s.event_id
FROM saved s WHERE (o.org_id,o.event_id)=(s.org_id,s.event_id) AND o.envelope_hash=s.envelope_hash AND o.payload=s.payload
