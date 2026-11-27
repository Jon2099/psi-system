-- A posting stays open only inside its creating transaction.
CREATE FUNCTION require_open_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    head posting%ROWTYPE;
BEGIN
    SELECT * INTO STRICT head FROM posting
    WHERE org_id = NEW.org_id AND id = NEW.posting_id FOR UPDATE;
    IF head.sealed_at IS NOT NULL OR NEW.posted_at <> head.posted_at THEN
        RAISE EXCEPTION 'Cannot append a ledger leg outside its open posting' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER stock_entry_open_head BEFORE INSERT ON stock_entry
    FOR EACH ROW EXECUTE FUNCTION require_open_posting();

CREATE FUNCTION immutable_posting() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR OLD.sealed_at IS NOT NULL OR
       (to_jsonb(NEW) - 'sealed_at') <> (to_jsonb(OLD) - 'sealed_at') THEN
        RAISE EXCEPTION 'Posting history is immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER posting_history BEFORE UPDATE OR DELETE ON posting
    FOR EACH ROW EXECUTE FUNCTION immutable_posting();

CREATE FUNCTION check_posting_at_commit() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    head posting%ROWTYPE;
    doc stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT head FROM posting WHERE org_id = NEW.org_id AND id = NEW.id;
    SELECT * INTO STRICT doc FROM stock_doc WHERE org_id = head.org_id AND id = head.doc_id;
    IF head.sealed_at IS NULL OR head.sealed_at < head.posted_at OR doc.status <> 'posted' THEN
        RAISE EXCEPTION 'Posting must be sealed with its document' USING ERRCODE = '23514';
    END IF;
    IF doc.kind <> 'receipt' THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM stock_doc_line WHERE org_id = doc.org_id AND doc_id = doc.id)
       OR EXISTS (
           SELECT FROM stock_doc_line l
           LEFT JOIN receipt_source r ON (r.org_id, r.doc_line_id) = (l.org_id, l.id)
           LEFT JOIN trade_line t ON (t.org_id, t.doc_line_id) = (l.org_id, l.id)
           LEFT JOIN stock_entry e ON (e.org_id, e.doc_line_id, e.posting_id) = (l.org_id, l.id, head.id)
           WHERE l.org_id = doc.org_id AND l.doc_id = doc.id
             AND (r.doc_line_id IS NULL OR t.posting_id IS DISTINCT FROM head.id
                  OR t.purchase_line_id IS DISTINCT FROM r.purchase_line_id OR t.base_qty <> l.base_qty
                  OR e.id IS NULL OR e.leg_no <> 1 OR e.warehouse_id <> l.warehouse_id
                  OR e.quality IS DISTINCT FROM l.target_quality OR e.delta_qty <> l.base_qty
                  OR e.delta_value <> t.cost_minor)
       ) THEN
        RAISE EXCEPTION 'Receipt lines, stock legs and trade snapshots must reconcile' USING ERRCODE = '23514';
    END IF;
    RETURN NULL;
END
$$;

CREATE CONSTRAINT TRIGGER posting_check_on_commit AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_posting_at_commit();

CREATE FUNCTION guard_stock_line() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    org uuid;
    doc uuid;
    state text;
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.org_id, NEW.id, NEW.doc_id) IS DISTINCT FROM (OLD.org_id, OLD.id, OLD.doc_id) THEN
        RAISE EXCEPTION 'Stock document line identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN org := OLD.org_id; doc := OLD.doc_id;
    ELSE org := NEW.org_id; doc := NEW.doc_id; END IF;
    SELECT status INTO STRICT state FROM stock_doc WHERE org_id = org AND id = doc FOR UPDATE;
    IF state = 'posted' THEN
        RAISE EXCEPTION 'Posted document lines are immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER stock_line_history BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION guard_stock_line();

CREATE TRIGGER finalized_stock_doc BEFORE UPDATE OR DELETE ON stock_doc
    FOR EACH ROW WHEN (OLD.status = 'posted') EXECUTE FUNCTION psi_reject_history_change();

CREATE FUNCTION guard_receipt_source() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    source_org uuid;
    line uuid;
    state text;
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.org_id, NEW.doc_line_id) IS DISTINCT FROM (OLD.org_id, OLD.doc_line_id) THEN
        RAISE EXCEPTION 'Receipt source identity is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN source_org := OLD.org_id; line := OLD.doc_line_id;
    ELSE source_org := NEW.org_id; line := NEW.doc_line_id; END IF;
    SELECT d.status INTO STRICT state FROM stock_doc d JOIN stock_doc_line l ON (l.org_id, l.doc_id) = (d.org_id, d.id)
    WHERE l.org_id = source_org AND l.id = line FOR UPDATE OF d;
    IF state = 'posted' THEN
        RAISE EXCEPTION 'Posted receipt source is immutable' USING ERRCODE = '23514';
    END IF;
    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER receipt_source_history BEFORE INSERT OR UPDATE OR DELETE ON receipt_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();
