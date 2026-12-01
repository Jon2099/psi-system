-- Bound issuance across all API replicas. Re-reading a cutoff uses its existing
-- snapshot and does not debit this counter. The insert and debit commit together.
CREATE TABLE finance_history_issue_window (
    org_id uuid PRIMARY KEY,
    minute timestamptz NOT NULL,
    issued integer NOT NULL CHECK (issued BETWEEN 1 AND 60)
);

CREATE FUNCTION finance_limit_history_issue() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    current_minute timestamptz := date_trunc('minute', clock_timestamp());
BEGIN
    INSERT INTO public.finance_history_issue_window AS w (org_id, minute, issued)
    VALUES (NEW.org_id, current_minute, 1)
    ON CONFLICT (org_id) DO UPDATE
        SET minute = GREATEST(w.minute, EXCLUDED.minute),
            issued = CASE WHEN w.minute < EXCLUDED.minute THEN 1 ELSE w.issued + 1 END
        WHERE w.minute < EXCLUDED.minute OR w.issued < 60;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'HISTORY_SNAPSHOT_RATE_LIMIT' USING ERRCODE = 'P7502';
    END IF;
    RETURN NEW;
END;
$$;
REVOKE ALL ON FUNCTION finance_limit_history_issue() FROM PUBLIC;
CREATE TRIGGER finance_history_issue_limit AFTER INSERT ON finance_history_cutoff
FOR EACH ROW EXECUTE FUNCTION finance_limit_history_issue();
