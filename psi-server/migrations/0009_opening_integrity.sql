ALTER TABLE opening_import ADD COLUMN business_date date, ADD COLUMN validation_error text;
UPDATE opening_import i SET business_date=coalesce(
    (SELECT d.business_date FROM stock_doc d WHERE d.org_id=i.org_id AND d.id=i.stock_doc_id),
    (i.created_at AT TIME ZONE o.timezone)::date)
FROM organization o WHERE o.id=i.org_id;
ALTER TABLE opening_import ALTER COLUMN business_date SET NOT NULL;
ALTER TABLE opening_import_row ADD COLUMN validated_facts jsonb;

CREATE FUNCTION guard_opening_row() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE batch_state text;
BEGIN
    IF TG_OP='DELETE' THEN
        RAISE EXCEPTION 'Opening source evidence is immutable' USING ERRCODE='23514';
    END IF;
    SELECT status INTO STRICT batch_state FROM opening_import
        WHERE org_id=NEW.org_id AND id=NEW.import_id FOR SHARE;
    IF TG_OP='INSERT' THEN
        IF batch_state='draft' AND NEW.status='pending' THEN RETURN NEW; END IF;
    ELSIF (OLD.org_id,OLD.id,OLD.import_id,OLD.row_no,OLD.payload) IS NOT DISTINCT FROM
          (NEW.org_id,NEW.id,NEW.import_id,NEW.row_no,NEW.payload) AND NEW.version=OLD.version+1 THEN
        IF batch_state='validating' AND OLD.status='pending' AND NEW.status IN ('valid','invalid') THEN RETURN NEW; END IF;
        IF batch_state='approved' AND OLD.status='valid' AND NEW.status='posted'
           AND OLD.validated_facts IS NOT DISTINCT FROM NEW.validated_facts THEN RETURN NEW; END IF;
    END IF;
    RAISE EXCEPTION 'Invalid opening row transition' USING ERRCODE='23514';
END
$$;
CREATE TRIGGER opening_row_history BEFORE INSERT OR UPDATE OR DELETE ON opening_import_row
    FOR EACH ROW EXECUTE FUNCTION guard_opening_row();

CREATE FUNCTION check_opening_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE batch opening_import%ROWTYPE;
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='opening') THEN RETURN NULL; END IF;
    SELECT * INTO STRICT batch FROM opening_import WHERE org_id=NEW.org_id AND stock_doc_id=NEW.doc_id AND posting_id=NEW.id;
    IF batch.status <> 'posted' OR batch.total_rows=0 OR batch.error_rows<>0
       OR (SELECT count(*) FROM opening_import_row WHERE org_id=batch.org_id AND import_id=batch.id)<>batch.total_rows
       OR (SELECT count(*) FROM stock_doc_line WHERE org_id=batch.org_id AND doc_id=NEW.doc_id)<>batch.total_rows
       OR (SELECT sum(delta_value) FROM stock_entry WHERE org_id=batch.org_id AND posting_id=NEW.id) IS DISTINCT FROM batch.total_minor::numeric
       OR NOT EXISTS (SELECT FROM stock_doc d WHERE d.org_id=batch.org_id AND d.id=NEW.doc_id AND d.created_by=batch.requested_by
               AND d.approved_by=batch.approved_by AND d.business_date=batch.business_date)
       OR EXISTS (
           SELECT FROM opening_import_row r
           LEFT JOIN stock_doc_line l ON (l.org_id,l.opening_import_id,l.opening_row_id)=(r.org_id,r.import_id,r.id)
           LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(r.org_id,l.id,NEW.id)
           WHERE r.org_id=batch.org_id AND r.import_id=batch.id AND (r.status<>'posted' OR l.doc_id IS DISTINCT FROM NEW.doc_id
               OR e.id IS NULL OR e.leg_no<>1 OR e.delta_qty<>l.base_qty OR e.delta_value IS DISTINCT FROM l.input_value_minor
               OR (e.quality,e.warehouse_id,e.sku_id,e.lot_id) IS DISTINCT FROM (l.target_quality,l.warehouse_id,l.sku_id,l.lot_id))
       ) THEN RAISE EXCEPTION 'Opening stock must reconcile to its approved import' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER opening_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_opening_posting();
