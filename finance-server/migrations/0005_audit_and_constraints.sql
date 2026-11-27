ALTER TABLE finance_command ADD CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    ADD CHECK (length(btrim(operation)) BETWEEN 1 AND 64);
ALTER TABLE finance_inbox ADD CHECK (length(btrim(producer)) BETWEEN 1 AND 64);
ALTER TABLE finance_outbox ADD CHECK (length(btrim(destination)) BETWEEN 1 AND 64);
ALTER TABLE bank_flow ADD CHECK (length(btrim(bank_reference)) BETWEEN 1 AND 128);
ALTER TABLE settlement ADD CHECK (bank_reference IS NULL OR length(btrim(bank_reference)) BETWEEN 1 AND 128);
ALTER TABLE bank_match_line
    ADD CHECK (length(btrim(batch_ref)) BETWEEN 1 AND 128),
    ADD CHECK (length(btrim(source_line_key)) BETWEEN 1 AND 128);
ALTER TABLE fund_fee ADD CHECK (length(btrim(source_line_key)) BETWEEN 1 AND 128);
ALTER TABLE fund_instruction ADD CHECK (length(btrim(counterparty_ref)) BETWEEN 1 AND 128);

CREATE INDEX finance_command_recorded ON finance_command (created_at);
CREATE INDEX finance_outbox_delivered ON finance_outbox (delivered_at) WHERE delivered_at IS NOT NULL;

CREATE FUNCTION prepare_finance_audit_partitions(base_date date)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
DECLARE
    start_date date = date_trunc('month', base_date)::date;
    stop_date date;
    partition_name text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('finance-audit-partitions',0));
    FOR month_offset IN 0..3 LOOP
        stop_date := (start_date + interval '1 month')::date;
        partition_name := 'finance_audit_' || to_char(start_date, 'YYYY_MM');
        IF to_regclass('public.' || partition_name) IS NULL THEN
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.finance_audit FOR VALUES FROM (%L) TO (%L)',
                partition_name, start_date::text || 'T00:00:00Z', stop_date::text || 'T00:00:00Z');
        END IF;
        start_date := stop_date;
    END LOOP;
END;
$$;
REVOKE ALL ON FUNCTION prepare_finance_audit_partitions(date) FROM PUBLIC;
SELECT prepare_finance_audit_partitions((clock_timestamp() AT TIME ZONE 'UTC')::date);

ALTER TABLE opening_import
    ADD COLUMN source_hash bytea NOT NULL DEFAULT '\x',
    ADD COLUMN reversal_ref uuid,
    ADD COLUMN reversed_at timestamptz,
    ADD COLUMN reversal_reason text;
ALTER TABLE opening_import ALTER COLUMN source_hash DROP DEFAULT;
ALTER TABLE opening_import DROP CONSTRAINT opening_import_status_check,
    DROP CONSTRAINT opening_import_check1;
ALTER TABLE opening_import ADD CHECK (status IN ('draft','validated','approved','posted','reversed')),
    ADD CHECK ((status IN ('approved','posted','reversed')) = (approved_by IS NOT NULL)),
    ADD CHECK ((status='reversed')=(reversal_ref IS NOT NULL AND reversed_at IS NOT NULL AND reversal_reason IS NOT NULL));
CREATE UNIQUE INDEX opening_import_source_hash ON opening_import (org_id,book,source_hash) WHERE octet_length(source_hash)>0;
