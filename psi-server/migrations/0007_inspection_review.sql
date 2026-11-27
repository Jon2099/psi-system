-- Approval binds the verified dates as well as the inspection version.
ALTER TABLE inspection ADD COLUMN reviewed_dates_at timestamptz,
    ADD CHECK (reviewed_dates_at IS NULL OR reviewed_by IS NOT NULL);

CREATE FUNCTION guard_inspection_edit() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF ROW(NEW.org_id,NEW.id,NEW.source_stock_line_id,NEW.sku_id,NEW.lot_id,NEW.inspector_id)
       IS DISTINCT FROM ROW(OLD.org_id,OLD.id,OLD.source_stock_line_id,OLD.sku_id,OLD.lot_id,OLD.inspector_id) THEN
        RAISE EXCEPTION 'Inspection source and inspector are immutable' USING ERRCODE='23514';
    END IF;
    IF ROW(NEW.inspected_at,NEW.result,NEW.qualified_qty,NEW.quarantined_qty,NEW.measured_temp,NEW.temperature_unit,NEW.evidence_ref)
       IS DISTINCT FROM ROW(OLD.inspected_at,OLD.result,OLD.qualified_qty,OLD.quarantined_qty,OLD.measured_temp,OLD.temperature_unit,OLD.evidence_ref) THEN
        IF OLD.status <> 'draft' OR NEW.status <> 'draft' OR NEW.version <> OLD.version+1 THEN
            RAISE EXCEPTION 'Editing a conclusion requires a new draft version' USING ERRCODE='23514';
        END IF;
        NEW.reviewed_by := NULL;
        NEW.reviewed_at := NULL;
        NEW.reviewed_version := NULL;
        NEW.reviewed_dates_at := NULL;
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER inspection_evidence BEFORE UPDATE ON inspection
    FOR EACH ROW EXECUTE FUNCTION guard_inspection_edit();

CREATE FUNCTION check_inspection_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    conclusion inspection%ROWTYPE;
BEGIN
    IF NOT EXISTS (SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='quality_change') THEN
        RETURN NULL;
    END IF;
    SELECT * INTO STRICT conclusion FROM inspection WHERE org_id=NEW.org_id AND disposition_doc_id=NEW.doc_id;
    IF conclusion.status <> 'posted'
       OR (SELECT count(*) FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
            <> (conclusion.qualified_qty>0)::int+(conclusion.quarantined_qty>0)::int
       OR EXISTS (
            SELECT FROM stock_doc_line l
            JOIN stock_doc_line src ON src.org_id=l.org_id AND src.id=conclusion.source_stock_line_id
            LEFT JOIN inspection_disposition d ON (d.org_id,d.doc_line_id)=(l.org_id,l.id)
            LEFT JOIN stock_entry neg ON (neg.org_id,neg.posting_id,neg.doc_line_id,neg.leg_no)=(l.org_id,NEW.id,l.id,1)
            LEFT JOIN stock_entry pos ON (pos.org_id,pos.posting_id,pos.doc_line_id,pos.leg_no)=(l.org_id,NEW.id,l.id,2)
            WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (
                d.inspection_id IS DISTINCT FROM conclusion.id OR d.outcome IS DISTINCT FROM l.target_quality
                OR (src.warehouse_id,src.sku_id,src.lot_id) IS DISTINCT FROM (l.warehouse_id,l.sku_id,l.lot_id)
                OR l.base_qty <> CASE d.outcome WHEN 'qualified' THEN conclusion.qualified_qty ELSE conclusion.quarantined_qty END
                OR neg.bucket_id IS DISTINCT FROM l.source_bucket_id OR pos.bucket_id IS DISTINCT FROM l.target_bucket_id
                OR neg.id IS NULL OR pos.id IS NULL OR neg.quality <> 'pending' OR pos.quality <> d.outcome
                OR neg.delta_qty <> -l.base_qty OR pos.delta_qty <> l.base_qty OR neg.delta_value <> -pos.delta_value
            )
       ) OR EXISTS (SELECT FROM stock_entry WHERE org_id=NEW.org_id AND posting_id=NEW.id AND leg_no>2) THEN
        RAISE EXCEPTION 'Inspection dispositions and ledger legs must reconcile' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER inspection_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_inspection_posting();
CREATE TRIGGER inspection_disposition_history BEFORE UPDATE OR DELETE ON inspection_disposition
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
