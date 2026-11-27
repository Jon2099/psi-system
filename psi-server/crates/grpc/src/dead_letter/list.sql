WITH candidates AS (
    SELECT o.event_id,o.aggregate_id,o.aggregate_version,o.event_type,d.last_failed_at AS failed_at,
           d.attempts,d.status,coalesce(d.error_code,'') AS error_code
    FROM outbox_dead_letter d JOIN outbox o ON (o.org_id,o.event_id,o.destination)=(d.org_id,d.event_id,d.destination)
    WHERE $2='outbox' AND d.org_id=$1 AND d.destination=$3 AND d.status=$4
    UNION ALL
    SELECT o.event_id,o.aggregate_id,o.aggregate_version,o.event_type,d.failed_at,
           (d.evidence->>'attempts')::integer,'archived',coalesce(d.evidence->>'error_code','')
    FROM psi_archive.outbox_dead_letter d JOIN outbox o
      ON (o.org_id,o.event_id,o.destination)=(d.org_id,d.event_id,d.destination)
    WHERE $2='outbox' AND d.org_id=$1 AND d.destination=$3 AND $4='archived'
    UNION ALL
    SELECT event_id,aggregate_id,aggregate_version,event_type,dead_at,attempts,'pending',coalesce(dead_reason,'')
    FROM consumer_inbox WHERE $2='inbox' AND org_id=$1 AND producer=$3 AND status='dead' AND $4='pending'
)
SELECT * FROM candidates
WHERE ($5::text='' OR event_type=$5)
  AND ($6::timestamptz IS NULL OR failed_at>=$6)
  AND ($7::timestamptz IS NULL OR failed_at<$7)
  AND ($8::timestamptz IS NULL OR (failed_at,event_id)<($8,$9::uuid))
ORDER BY failed_at DESC,event_id DESC LIMIT $10
