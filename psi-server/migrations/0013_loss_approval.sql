ALTER TABLE stock_doc ADD COLUMN last_edited_by uuid,
    ADD FOREIGN KEY (org_id,last_edited_by) REFERENCES member(org_id,id);
ALTER TABLE stock_doc_approval_history ADD COLUMN reviewed_content jsonb;

-- Recover an old loss bucket only where a single immutable outbound leg proves it.
ALTER TABLE stock_doc_line DISABLE TRIGGER stock_line_history;
UPDATE stock_doc_line l SET loss_bucket_id=e.bucket_id
FROM stock_doc d JOIN stock_entry e ON (e.org_id,e.doc_id)=(d.org_id,d.id)
WHERE d.kind='loss' AND d.status='posted' AND e.delta_qty=-l.base_qty
  AND (e.org_id,e.doc_id,e.doc_line_id,e.warehouse_id,e.sku_id,e.lot_id)=(l.org_id,l.doc_id,l.id,l.warehouse_id,l.sku_id,l.lot_id)
  AND l.loss_bucket_id IS NULL AND NOT EXISTS(SELECT FROM stock_entry x
      WHERE (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.id<>e.id);
ALTER TABLE stock_doc_line ENABLE TRIGGER stock_line_history;

CREATE FUNCTION loss_review_content(tenant uuid, doc uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('business_date',d.business_date,'lines',coalesce((
        SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
            'line_id',l.id,'line_no',l.line_no,'warehouse_id',l.warehouse_id,'sku_id',l.sku_id,'sku_description',l.sku_description,
            'loss_bucket_id',l.loss_bucket_id,'quality',b.quality,'tracking_mode',l.tracking_mode,
            'lot_id',CASE WHEN l.tracking_mode='lot' THEN l.lot_id END,'serial_no',CASE WHEN l.tracking_mode='serial' THEN lot.internal_no END,
            'base_qty',l.base_qty::text,'unit_code',l.unit_code,'unit_qty',l.unit_qty::text,'base_per_unit',l.base_per_unit::text,
            'responsible_member_id',l.responsible_member_id,'loss_reason_code',l.loss_reason_code,'reason',l.reason,'evidence_ref',l.evidence_ref))
            ORDER BY l.line_no)
        FROM stock_doc_line l LEFT JOIN stock_balance b ON (b.org_id,b.id)=(l.org_id,l.loss_bucket_id)
        JOIN lot ON (lot.org_id,lot.id)=(l.org_id,l.lot_id) WHERE l.org_id=d.org_id AND l.doc_id=d.id),'[]'::jsonb))
    FROM stock_doc d WHERE d.org_id=tenant AND d.id=doc AND d.kind='loss'
$$;

CREATE FUNCTION protect_loss_lines() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE row_org uuid; row_doc uuid;
BEGIN
    IF TG_OP='DELETE' THEN row_org:=OLD.org_id; row_doc:=OLD.doc_id;
    ELSE row_org:=NEW.org_id; row_doc:=NEW.doc_id; END IF;
    -- guard_stock_line locks the same document, including for edits made outside the HTTP API.
    IF EXISTS(SELECT FROM stock_doc WHERE org_id=row_org AND id=row_doc AND kind='loss' AND status<>'draft' FOR UPDATE) THEN
        RAISE EXCEPTION 'Withdraw the loss document before changing reviewed lines' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER stock_line_loss_review BEFORE INSERT OR UPDATE OR DELETE ON stock_doc_line
    FOR EACH ROW EXECUTE FUNCTION protect_loss_lines();

CREATE FUNCTION check_loss_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE d stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT d FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id;
    IF d.kind<>'loss' THEN RETURN NULL; END IF;
    IF NOT EXISTS (SELECT FROM stock_doc_approval_history h
        WHERE h.org_id=d.org_id AND h.doc_id=d.id AND h.doc_version=d.version-1 AND h.action='approve'
          AND h.actor_id=d.approved_by AND h.reviewed_content=loss_review_content(d.org_id,d.id))
       OR NOT EXISTS (SELECT FROM stock_doc_line WHERE org_id=d.org_id AND doc_id=d.id)
       OR EXISTS (SELECT FROM stock_doc_line l LEFT JOIN stock_entry e
           ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
           WHERE l.org_id=d.org_id AND l.doc_id=d.id AND (e.id IS NULL OR e.leg_no<>1 OR e.bucket_id IS DISTINCT FROM l.loss_bucket_id
              OR e.delta_qty<>-l.base_qty OR e.delta_value>0 OR l.loss_reason_code IS NULL OR l.responsible_member_id IS NULL
              OR nullif(btrim(l.evidence_ref),'') IS NULL OR nullif(btrim(l.reason),'') IS NULL))
    THEN RAISE EXCEPTION 'Loss must post exactly the approved document and source buckets' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER loss_posting_check AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_loss_posting();

CREATE FUNCTION guard_loss_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.version<>OLD.version+1 OR (OLD.org_id,OLD.id,OLD.kind,OLD.doc_no,OLD.created_by) IS DISTINCT FROM
        (NEW.org_id,NEW.id,NEW.kind,NEW.doc_no,NEW.created_by)
        OR NOT (CASE OLD.status
            WHEN 'draft' THEN NEW.status IN ('draft','submitted','cancelled')
            WHEN 'submitted' THEN NEW.status IN ('approved','draft','cancelled')
            WHEN 'approved' THEN NEW.status IN ('posted','draft','cancelled')
            ELSE false END)
        OR ((OLD.status,NEW.status)<>('draft','draft') AND
            (to_jsonb(OLD)-'status'-'version'-'approved_by')<>(to_jsonb(NEW)-'status'-'version'-'approved_by'))
        OR (NEW.status IN ('approved','posted') AND NEW.approved_by IS NOT DISTINCT FROM NEW.last_edited_by)
        OR (NEW.status='posted' AND NEW.approved_by IS DISTINCT FROM OLD.approved_by)
    THEN RAISE EXCEPTION 'Invalid loss approval transition or content change' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER loss_state_machine BEFORE UPDATE ON stock_doc
    FOR EACH ROW WHEN (OLD.kind='loss') EXECUTE FUNCTION guard_loss_transition();
