WITH candidate AS (
    SELECT j.org_id FROM job_schedule j
    WHERE j.job_name='inventory_daily_balance' AND j.next_run_at<=now() AND (j.lease_until IS NULL OR j.lease_until<=now())
        AND EXISTS(SELECT FROM report_dirty r JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id)
            WHERE r.org_id=j.org_id AND r.business_date<(now() AT TIME ZONE w.timezone)::date)
    ORDER BY j.next_run_at,j.org_id LIMIT 1 FOR UPDATE OF j SKIP LOCKED
)
UPDATE job_schedule j SET lease_id=$1,lease_until=clock_timestamp()+interval '5 minutes',last_started_at=clock_timestamp()
FROM candidate c WHERE j.org_id=c.org_id AND j.job_name='inventory_daily_balance' RETURNING j.org_id
