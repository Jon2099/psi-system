-- Both source tables use the document lock when checking whether its evidence is sealed.
CREATE TRIGGER shipment_source_history BEFORE INSERT OR UPDATE OR DELETE ON shipment_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();

CREATE FUNCTION check_shipment_posting() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id AND kind='shipment') THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM trade_posting t JOIN stock_doc d ON (d.org_id,d.id)=(t.org_id,t.doc_id)
         WHERE t.org_id=NEW.org_id AND t.posting_id=NEW.id AND t.doc_id=NEW.doc_id AND t.trade_type='shipment' AND t.partner_id=d.partner_id)
       OR NOT EXISTS(SELECT FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
       OR EXISTS (
           SELECT FROM stock_doc_line l
           LEFT JOIN shipment_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
           LEFT JOIN reservation r ON (r.org_id,r.id)=(s.org_id,s.reservation_id)
           LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
           LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
           WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (r.id IS NULL OR t.posting_id IS DISTINCT FROM NEW.id
               OR t.sales_line_id IS DISTINCT FROM r.sales_line_id OR t.base_qty<>l.base_qty OR e.id IS NULL
               OR (e.leg_no,e.quality,e.bucket_id,e.delta_qty,e.delta_value) IS DISTINCT FROM
                  (1,'qualified'::text,r.bucket_id,-l.base_qty,-t.cost_minor))
       ) OR EXISTS (
           SELECT FROM (
               SELECT s.reservation_id,sum(l.base_qty) AS qty FROM stock_doc_line l JOIN shipment_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
               WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id GROUP BY s.reservation_id
           ) picks FULL JOIN (
               SELECT reservation_id,sum(quantity) AS qty FROM reservation_event
               WHERE org_id=NEW.org_id AND posting_id=NEW.id AND kind='ship' GROUP BY reservation_id
           ) events USING(reservation_id) WHERE picks.qty IS DISTINCT FROM events.qty
       ) THEN RAISE EXCEPTION 'Shipment picks, reservations, stock and trade lines must reconcile' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER shipment_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_shipment_posting();

CREATE FUNCTION protect_trade_line() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE sealed timestamptz;
BEGIN
    IF TG_OP='INSERT' THEN
        SELECT sealed_at INTO STRICT sealed FROM posting WHERE org_id=NEW.org_id AND id=NEW.posting_id FOR UPDATE;
        IF sealed IS NULL THEN RETURN NEW; END IF;
    ELSIF TG_OP='UPDATE' AND (to_jsonb(NEW)-'finance_entry_id')=(to_jsonb(OLD)-'finance_entry_id')
        AND (OLD.finance_entry_id IS NULL OR NEW.finance_entry_id IS NOT DISTINCT FROM OLD.finance_entry_id) THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'Trade evidence is immutable apart from its first finance entry link' USING ERRCODE='23514';
END
$$;
CREATE TRIGGER trade_line_history BEFORE INSERT OR UPDATE OR DELETE ON trade_line
    FOR EACH ROW EXECUTE FUNCTION protect_trade_line();

CREATE FUNCTION require_open_shipment_event() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
        WHERE p.org_id=NEW.org_id AND p.id=NEW.posting_id AND d.kind='shipment' AND p.sealed_at IS NULL
        AND p.posted_at=NEW.occurred_at FOR UPDATE OF p)
    THEN RAISE EXCEPTION 'Ship events require their open shipment posting' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER shipment_event_history BEFORE INSERT ON reservation_event
    FOR EACH ROW WHEN (NEW.kind='ship') EXECUTE FUNCTION require_open_shipment_event();
