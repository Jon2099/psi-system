CREATE FUNCTION psi_reject_history_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'Historical rows in % are append-only', TG_TABLE_NAME USING ERRCODE = '23514';
END
$$;

CREATE TRIGGER stock_entry_append_only BEFORE UPDATE OR DELETE ON stock_entry
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER approval_history_append_only BEFORE UPDATE OR DELETE ON stock_doc_approval_history
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER reservation_event_append_only BEFORE UPDATE OR DELETE ON reservation_event
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER audit_event_append_only BEFORE UPDATE OR DELETE ON audit_event
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE FUNCTION protect_lot_dates() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.date_locked_at IS NOT NULL AND
       ROW(OLD.date_locked_at, OLD.produced_on, OLD.expires_on, OLD.date_source, OLD.date_rule_version,
           OLD.verified_at, OLD.verified_by, OLD.label_snapshot)
       IS DISTINCT FROM
       ROW(NEW.date_locked_at, NEW.produced_on, NEW.expires_on, NEW.date_source, NEW.date_rule_version,
           NEW.verified_at, NEW.verified_by, NEW.label_snapshot)
    THEN
        RAISE EXCEPTION 'Released lot dates and evidence are immutable' USING ERRCODE = '23514';
    END IF;
    IF ROW(OLD.produced_on, OLD.expires_on, OLD.date_source, OLD.date_rule_version, OLD.label_snapshot)
        IS DISTINCT FROM ROW(NEW.produced_on, NEW.expires_on, NEW.date_source, NEW.date_rule_version, NEW.label_snapshot)
    THEN
        IF NEW.version <= OLD.version THEN
            RAISE EXCEPTION 'Editing lot dates requires a new version' USING ERRCODE = '23514';
        END IF;
        IF NEW.verified_at IS NOT DISTINCT FROM OLD.verified_at THEN
            NEW.verified_at := NULL;
            NEW.verified_by := NULL;
        END IF;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER lot_dates_immutable_after_release BEFORE UPDATE ON lot
    FOR EACH ROW EXECUTE FUNCTION protect_lot_dates();
