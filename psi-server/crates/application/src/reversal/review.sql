WITH prior AS MATERIALIZED (
    SELECT status FROM stock_doc WHERE org_id=$1 AND id=$2 FOR UPDATE
), updated AS (
    UPDATE stock_doc d SET status=$5,version=d.version+1,
        approved_by=CASE WHEN $5='approved' THEN $3 ELSE NULL END
    FROM prior WHERE d.org_id=$1 AND d.id=$2
    RETURNING d.version,prior.status AS from_status
)
INSERT INTO stock_doc_approval_history(org_id,id,doc_id,doc_version,action,from_status,to_status,actor_id,
    occurred_at,reason,reviewed_content)
SELECT $1,$7,$2,version,$4,from_status,$5,$3,clock_timestamp(),$6,$8 FROM updated
