CREATE TABLE psi_archive.audit_month (
    first_day date PRIMARY KEY CHECK (extract(day FROM first_day)=1),
    seal_id uuid NOT NULL UNIQUE,
    sealed_at timestamptz NOT NULL DEFAULT now(),
    detached_at timestamptz,
    file_sha256 text,
    row_count bigint CHECK (row_count>=0),
    CHECK ((detached_at IS NULL)=(file_sha256 IS NULL)),
    CHECK ((detached_at IS NULL)=(row_count IS NULL)),
    CHECK (file_sha256 IS NULL OR file_sha256 ~ '^[0-9a-f]{64}$')
);

CREATE TRIGGER audit_month_seal_immutable BEFORE DELETE OR UPDATE OF first_day,seal_id,sealed_at ON psi_archive.audit_month
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER audit_month_receipt_immutable BEFORE UPDATE ON psi_archive.audit_month
    FOR EACH ROW WHEN (OLD.detached_at IS NOT NULL) EXECUTE FUNCTION psi_reject_history_change();

CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON public.audit_event
    FOR EACH STATEMENT EXECUTE FUNCTION psi_reject_history_change();
DO $$
DECLARE child regclass;
BEGIN
    FOR child IN SELECT inhrelid::regclass FROM pg_inherits WHERE inhparent='public.audit_event'::regclass LOOP
        EXECUTE format('CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON %s
            FOR EACH STATEMENT EXECUTE FUNCTION public.psi_reject_history_change()',child);
    END LOOP;
END $$;

CREATE OR REPLACE FUNCTION ensure_psi_partitions(month_start date) RETURNS void
LANGUAGE plpgsql SET timezone = 'UTC' SET search_path = pg_catalog, public AS $$
DECLARE
    first_day date := date_trunc('month', month_start)::date;
    next_month date := (first_day + interval '1 month')::date;
    suffix text := to_char(first_day, 'YYYY_MM');
    parent text;
    child text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('psi_monthly_partitions', 0));
    FOREACH parent IN ARRAY ARRAY['audit_event','inventory_daily_balance'] LOOP
        IF parent='audit_event' AND EXISTS (
            SELECT FROM psi_archive.audit_month m WHERE m.first_day=date_trunc('month',month_start)::date
                AND m.detached_at IS NOT NULL
        ) THEN
            CONTINUE;
        END IF;
        child := parent || '_' || suffix;
        IF to_regclass(format('public.%I',child)) IS NULL THEN
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.%I FOR VALUES FROM (%L) TO (%L)',
                child,parent,first_day,next_month);
            IF parent='audit_event' THEN
                EXECUTE format('CREATE TRIGGER audit_event_no_truncate BEFORE TRUNCATE ON public.%I
                    FOR EACH STATEMENT EXECUTE FUNCTION public.psi_reject_history_change()',child);
            END IF;
        ELSIF NOT EXISTS (SELECT FROM pg_inherits
            WHERE inhrelid=to_regclass(format('public.%I',child)) AND inhparent=to_regclass(format('public.%I',parent))
                AND NOT inhdetachpending) THEN
            RAISE EXCEPTION 'relation % is not an attached partition of %',child,parent;
        END IF;
    END LOOP;
END
$$;

SELECT ensure_psi_partitions(((now() AT TIME ZONE 'UTC') + (n * interval '1 month'))::date)
FROM generate_series(0,3) n;
