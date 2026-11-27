-- Run under the migration/partition maintenance role. Audit boundaries are UTC.
CREATE FUNCTION ensure_psi_partitions(month_start date) RETURNS void
LANGUAGE plpgsql SET timezone = 'UTC' AS $$
DECLARE
    first_day date := date_trunc('month', month_start)::date;
    next_month date := (first_day + interval '1 month')::date;
    suffix text := to_char(first_day, 'YYYY_MM');
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('psi_monthly_partitions', 0));
    EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF audit_event FOR VALUES FROM (%L) TO (%L)',
                   'audit_event_' || suffix, first_day, next_month);
    EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF inventory_daily_balance FOR VALUES FROM (%L) TO (%L)',
                   'inventory_daily_balance_' || suffix, first_day, next_month);
END
$$;

REVOKE ALL ON FUNCTION ensure_psi_partitions(date) FROM PUBLIC;
SELECT ensure_psi_partitions((now() AT TIME ZONE 'UTC')::date);
SELECT ensure_psi_partitions(((now() AT TIME ZONE 'UTC') + interval '1 month')::date);
