ALTER TABLE transfer_line ADD COLUMN planned_bucket_id uuid,
    ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version>0),
    ADD FOREIGN KEY(org_id,planned_bucket_id,source_warehouse_id,sku_id,lot_id)
        REFERENCES stock_balance(org_id,id,warehouse_id,sku_id,lot_id);
UPDATE transfer_line t SET planned_bucket_id=e.bucket_id FROM stock_entry e
    WHERE (t.org_id,t.dispatch_line_id)=(e.org_id,e.doc_line_id) AND e.leg_no=1 AND e.delta_qty=-t.dispatched;
CREATE INDEX transfer_source ON transfer_line(org_id,source_warehouse_id,dispatch_line_id);
CREATE INDEX transfer_destination ON transfer_line(org_id,destination_warehouse_id,dispatch_line_id);

-- A transit loss is managed by the receiving business warehouse. Never grant access to a system warehouse.
CREATE VIEW loss_line_scope AS
    SELECT l.org_id,l.id AS line_id,l.doc_id,coalesce(t.destination_warehouse_id,l.warehouse_id) AS warehouse_id,
        t.dispatch_line_id
    FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id) AND d.kind='loss'
    LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.action='loss'
    LEFT JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(x.org_id,x.dispatch_line_id);

CREATE TRIGGER transfer_leg_immutable BEFORE UPDATE OR DELETE ON transfer_leg
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

-- The dispatch line identifies the two business warehouses independently of the materialized posting buckets.
CREATE FUNCTION check_transfer_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE doc_kind text; bad boolean;
BEGIN
    SELECT d.kind INTO STRICT doc_kind FROM stock_doc d WHERE d.org_id=NEW.org_id AND d.id=NEW.doc_id;
    IF doc_kind NOT IN ('transfer_dispatch','transfer_receive','transfer_back','loss') THEN RETURN NULL; END IF;
    IF doc_kind='loss' AND NOT EXISTS(SELECT FROM stock_doc_line l JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
        WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id) THEN RETURN NULL; END IF;
    SELECT bool_or(
        t.dispatch_line_id IS NULL OR NOT coalesce(w.system_managed AND w.kind='transit',false)
        OR e.id IS NULL OR e.delta_qty<>-l.base_qty
        OR CASE WHEN doc_kind='loss' THEN x.action IS DISTINCT FROM 'loss' OR f.id IS NOT NULL OR e.warehouse_id<>t.transit_warehouse_id
            OR l.loss_bucket_id IS DISTINCT FROM e.bucket_id OR l.loss_reason_code IS DISTINCT FROM 'transit_shortage'
        ELSE f.id IS NULL OR f.delta_qty<>l.base_qty OR f.delta_value<>-e.delta_value
            OR l.source_bucket_id IS DISTINCT FROM e.bucket_id OR l.target_bucket_id IS DISTINCT FROM f.bucket_id
            OR CASE WHEN doc_kind='transfer_dispatch' THEN
                e.warehouse_id<>t.source_warehouse_id OR f.warehouse_id<>t.transit_warehouse_id OR e.quality<>f.quality OR t.dispatched<>l.base_qty
                OR t.planned_bucket_id IS DISTINCT FROM e.bucket_id
            ELSE e.warehouse_id<>t.transit_warehouse_id OR
                (doc_kind='transfer_receive' AND (x.action IS DISTINCT FROM 'receive' OR f.warehouse_id<>t.destination_warehouse_id)) OR
                (doc_kind='transfer_back' AND (x.action IS DISTINCT FROM 'send_back' OR f.warehouse_id<>t.source_warehouse_id)) END END
    ) INTO bad
    FROM stock_doc_line l LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id)
    LEFT JOIN transfer_line t ON t.org_id=l.org_id AND t.dispatch_line_id=CASE WHEN doc_kind='transfer_dispatch' THEN l.id ELSE x.dispatch_line_id END
    LEFT JOIN warehouse w ON (w.org_id,w.id)=(t.org_id,t.transit_warehouse_id)
    LEFT JOIN stock_entry e ON e.org_id=l.org_id AND e.posting_id=NEW.id AND e.doc_line_id=l.id AND e.leg_no=1
    LEFT JOIN stock_entry f ON f.org_id=l.org_id AND f.posting_id=NEW.id AND f.doc_line_id=l.id AND f.leg_no=2
    WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id;
    IF bad IS DISTINCT FROM false OR EXISTS(SELECT FROM stock_entry WHERE org_id=NEW.org_id AND posting_id=NEW.id AND leg_no>2) THEN
        RAISE EXCEPTION 'Transfer posting differs from its dispatch route or legs' USING ERRCODE='23514';
    END IF;
    PERFORM verify_transfer_totals(NEW.org_id,x.dispatch_line_id) FROM transfer_leg x
        JOIN stock_doc_line l ON (l.org_id,l.id)=(x.org_id,x.doc_line_id) WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER transfer_posting_check AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_transfer_posting();
CREATE INDEX warehouse_open_transit ON warehouse(org_id,id) WHERE enabled AND system_managed;

CREATE FUNCTION guard_transfer_line() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR (to_jsonb(NEW)-ARRAY['version','received','sent_back','lost']) IS DISTINCT FROM
        (to_jsonb(OLD)-ARRAY['version','received','sent_back','lost']) OR NEW.version<>OLD.version+1 THEN
        RAISE EXCEPTION 'Transfer origin and route are immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_line_history BEFORE UPDATE OR DELETE ON transfer_line FOR EACH ROW EXECUTE FUNCTION guard_transfer_line();

CREATE FUNCTION verify_transfer_totals(tenant uuid,origin uuid) RETURNS void LANGUAGE plpgsql AS $$
DECLARE consistent boolean;
BEGIN
    SELECT t.received=coalesce(sum(e.delta_qty) FILTER(WHERE x.action='receive'),0)
       AND t.sent_back=coalesce(sum(e.delta_qty) FILTER(WHERE x.action='send_back'),0)
       AND t.lost=-coalesce(sum(e.delta_qty) FILTER(WHERE x.action='loss'),0)
    INTO STRICT consistent FROM transfer_line t
    LEFT JOIN transfer_leg x ON (x.org_id,x.dispatch_line_id)=(t.org_id,t.dispatch_line_id)
    LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(x.org_id,x.doc_line_id)
       AND e.leg_no=CASE x.action WHEN 'loss' THEN 1 ELSE 2 END
       AND NOT EXISTS(SELECT FROM reversal_source r WHERE r.org_id=e.org_id AND r.original_line_id=e.doc_line_id AND r.effective_posting_id IS NOT NULL)
    WHERE t.org_id=tenant AND t.dispatch_line_id=origin GROUP BY t.org_id,t.dispatch_line_id;
    IF NOT consistent THEN RAISE EXCEPTION 'Transfer totals differ from effective movements' USING ERRCODE='23514'; END IF;
    IF EXISTS(SELECT FROM transfer_line t JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
        JOIN stock_balance b ON (b.org_id,b.id)=(e.org_id,e.bucket_id)
        WHERE t.org_id=tenant AND t.dispatch_line_id=origin AND NOT EXISTS(SELECT FROM reversal_source rev WHERE rev.org_id=tenant
            AND rev.original_line_id=origin AND rev.effective_posting_id IS NOT NULL)
        AND (b.on_hand<>t.dispatched-t.received-t.sent_back-t.lost OR b.value<>(
            SELECT coalesce(sum(m.delta_value),0) FROM stock_entry m WHERE (m.org_id,m.bucket_id)=(b.org_id,b.id)))) THEN
        RAISE EXCEPTION 'Transit bucket differs from its remaining quantity or carried cost' USING ERRCODE='23514';
    END IF;
END $$;
CREATE FUNCTION check_transfer_totals() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM verify_transfer_totals(NEW.org_id,NEW.dispatch_line_id);
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER transfer_line_totals AFTER INSERT OR UPDATE ON transfer_line DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_transfer_totals();

CREATE FUNCTION guard_transfer_origin() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,NEW.transit_warehouse_id)
        WHERE l.org_id=NEW.org_id AND l.id=NEW.dispatch_line_id AND d.kind='transfer_dispatch' AND d.status='draft'
        AND w.system_managed AND w.kind='transit' AND w.enabled AND l.base_qty=NEW.dispatched AND NEW.planned_bucket_id IS NOT NULL
        AND NEW.received=0 AND NEW.sent_back=0 AND NEW.lost=0 FOR SHARE OF d,w) THEN
        RAISE EXCEPTION 'Invalid transfer origin' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_origin BEFORE INSERT ON transfer_line FOR EACH ROW EXECUTE FUNCTION guard_transfer_origin();

CREATE FUNCTION guard_transfer_leg() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,NEW.dispatch_line_id)
        JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
        WHERE l.org_id=NEW.org_id AND l.id=NEW.doc_line_id AND d.status='draft'
          AND (d.kind,l.warehouse_id)=CASE NEW.action
              WHEN 'receive' THEN ROW('transfer_receive'::text,t.destination_warehouse_id)
              WHEN 'send_back' THEN ROW('transfer_back'::text,t.source_warehouse_id)
              ELSE ROW('loss'::text,t.transit_warehouse_id) END FOR SHARE OF d) THEN
        RAISE EXCEPTION 'Invalid transfer leg source or warehouse' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER transfer_leg_source BEFORE INSERT ON transfer_leg FOR EACH ROW EXECUTE FUNCTION guard_transfer_leg();
