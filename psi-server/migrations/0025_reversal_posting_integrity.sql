CREATE FUNCTION guard_reviewed_reversal_line() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE parent stock_doc%ROWTYPE;
BEGIN
    IF TG_OP='DELETE' THEN
        SELECT * INTO STRICT parent FROM stock_doc WHERE (org_id,id)=(OLD.org_id,OLD.doc_id) FOR SHARE;
    ELSE
        SELECT * INTO STRICT parent FROM stock_doc WHERE (org_id,id)=(NEW.org_id,NEW.doc_id) FOR SHARE;
    END IF;
    IF parent.kind='reversal' AND parent.status<>'draft' THEN
        RAISE EXCEPTION 'Reviewed reversal lines are immutable' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER reviewed_reversal_line BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION guard_reviewed_reversal_line();

CREATE FUNCTION check_reversal_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    doc stock_doc%ROWTYPE;
    source_id uuid;
    source_doc uuid;
BEGIN
    SELECT * INTO STRICT doc FROM stock_doc WHERE (org_id,id)=(NEW.org_id,NEW.doc_id);
    IF doc.kind<>'reversal' THEN RETURN NULL; END IF;
    SELECT DISTINCT p.id,p.doc_id INTO STRICT source_id,source_doc FROM reversal_source s
    JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(orig.org_id,orig.doc_id)
    WHERE s.org_id=doc.org_id AND s.doc_id=doc.id AND p.sealed_at IS NOT NULL AND p.id<>NEW.id;

    IF NOT EXISTS (SELECT FROM stock_doc_approval_history h WHERE (h.org_id,h.doc_id)=(doc.org_id,doc.id)
        AND h.action='approve' AND h.doc_version=doc.version-1 AND h.actor_id=doc.approved_by
        AND h.actor_id<>doc.created_by)
    OR EXISTS (SELECT FROM stock_doc_line l LEFT JOIN reversal_source s ON (s.org_id,s.doc_line_id)=(l.org_id,l.id)
        LEFT JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
        WHERE (l.org_id,l.doc_id)=(doc.org_id,doc.id) AND (s.effective_posting_id IS DISTINCT FROM NEW.id
        OR (l.warehouse_id,l.sku_id,l.lot_id,l.base_qty,l.line_no,l.unit_code,l.unit_qty,l.base_per_unit,l.tracking_mode)
           IS DISTINCT FROM (orig.warehouse_id,orig.sku_id,orig.lot_id,orig.base_qty,orig.line_no,orig.unit_code,orig.unit_qty,orig.base_per_unit,orig.tracking_mode)))
    OR EXISTS (SELECT FROM stock_doc_line orig WHERE (orig.org_id,orig.doc_id)=(doc.org_id,source_doc)
        AND NOT EXISTS(SELECT FROM reversal_source s WHERE (s.org_id,s.doc_id,s.original_line_id)=(doc.org_id,doc.id,orig.id))) THEN
        RAISE EXCEPTION 'Reversal must cover the entire approved source posting' USING ERRCODE='23514';
    END IF;

    IF EXISTS (WITH expected AS (
        SELECT s.doc_line_id,e.leg_no,e.bucket_id,e.warehouse_id,e.sku_id,e.lot_id,e.quality,-e.delta_qty AS qty,-e.delta_value AS value
        FROM reversal_source s JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(s.org_id,s.original_line_id,source_id)
        WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id)
    ), actual AS (
        SELECT doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,delta_qty AS qty,delta_value AS value
        FROM stock_entry WHERE (org_id,posting_id)=(doc.org_id,NEW.id)
    ) SELECT FROM expected FULL JOIN actual USING (doc_line_id,leg_no,bucket_id,warehouse_id,sku_id,lot_id,quality,qty,value)
      WHERE expected.doc_line_id IS NULL OR actual.doc_line_id IS NULL) THEN
        RAISE EXCEPTION 'Reversal ledger differs from exact inverse of source legs' USING ERRCODE='23514';
    END IF;

    IF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,source_id)) THEN
        IF NOT EXISTS (SELECT FROM reversal_request r JOIN trade_posting t
            ON (t.org_id,t.doc_id,t.finance_hold_id)=(r.org_id,r.doc_id,r.hold_id)
            WHERE (r.org_id,r.doc_id,r.original_posting_id,r.state)=(doc.org_id,doc.id,source_id,'posted')
              AND t.posting_id=NEW.id AND t.trade_type='reversal')
        OR EXISTS (SELECT FROM reversal_source s
            LEFT JOIN trade_line orig ON (orig.org_id,orig.doc_line_id,orig.posting_id)=(s.org_id,s.original_line_id,source_id)
            LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id,t.posting_id)=(s.org_id,s.doc_line_id,NEW.id)
            WHERE (s.org_id,s.doc_id)=(doc.org_id,doc.id) AND (orig.doc_line_id IS NULL OR t.doc_line_id IS NULL
              OR (t.original_line_id,t.purchase_line_id,t.sales_line_id,t.base_qty,t.net_price_per_base,t.amount_minor,t.cost_minor)
              IS DISTINCT FROM (orig.doc_line_id,orig.purchase_line_id,orig.sales_line_id,orig.base_qty,orig.net_price_per_base,orig.amount_minor,orig.cost_minor))) THEN
            RAISE EXCEPTION 'Reversal trade lines must match the held original' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,NEW.id)) THEN
        RAISE EXCEPTION 'Inventory-only reversal cannot create a trade' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER reversal_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_reversal_posting();

-- Use the business warehouse responsible for a transit shortage when authorizing a correction.
CREATE VIEW reversal_original_scope AS
    SELECT l.org_id,l.doc_id,l.id,coalesce(t.destination_warehouse_id,l.warehouse_id) AS warehouse_id
    FROM stock_doc_line l
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.action='loss'
    LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(x.org_id,x.dispatch_line_id);
