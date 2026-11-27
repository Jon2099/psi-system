WITH candidates AS (
    SELECT producer,event_id,payload,envelope_hash FROM consumer_inbox
    WHERE status IN ('applied','rejected') AND processed_at<now()-interval '90 days' AND archived_at IS NULL
        AND envelope_hash=psi_event_digest(event_id,event_type,org_id,aggregate_id,aggregate_version,occurred_at,correlation_id,payload)
    ORDER BY processed_at,event_id LIMIT 200 FOR UPDATE SKIP LOCKED
), saved AS (
    INSERT INTO psi_archive.consumer_inbox(producer,event_id,payload,envelope_hash)
    SELECT producer,event_id,payload,envelope_hash FROM candidates RETURNING producer,event_id,archived_at,envelope_hash,payload
)
UPDATE consumer_inbox i SET payload=NULL,archived_at=s.archived_at,
    archive_ref='psi_archive.consumer_inbox/'||s.producer||'/'||s.event_id
FROM saved s WHERE (i.producer,i.event_id)=(s.producer,s.event_id) AND i.envelope_hash=s.envelope_hash AND i.payload=s.payload
