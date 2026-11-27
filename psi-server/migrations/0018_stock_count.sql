ALTER TABLE count_scope ADD COLUMN empty_checked_by uuid,
    ADD COLUMN empty_checked_at timestamptz,
    ADD FOREIGN KEY (org_id,empty_checked_by) REFERENCES member(org_id,id),
    ADD CHECK ((empty_checked_by IS NULL)=(empty_checked_at IS NULL));
ALTER TABLE count_result ADD COLUMN estimated_value_minor bigint CHECK (estimated_value_minor >= 0);
ALTER TABLE stock_doc_approval_history DROP CONSTRAINT stock_doc_approval_history_action_check,
    ADD CHECK (action IN ('submit','approve','reject','withdraw_approval','cancel','confirm'));

CREATE FUNCTION count_review_content(tenant uuid,doc uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object('business_date',d.business_date,'scopes',(
        SELECT jsonb_agg(jsonb_build_object('scope_id',s.id,'warehouse_id',s.warehouse_id,'sku_id',s.sku_id,
            'frozen_by',s.frozen_by,'empty_checked_by',s.empty_checked_by,'results',coalesce((
                SELECT jsonb_agg(jsonb_build_object('bucket_id',r.bucket_id,'lot_id',r.lot_id,'book_qty',r.book_qty::text,
                    'actual_qty',r.actual_qty::text,'counted_by',r.counted_by,'estimated_value_minor',r.estimated_value_minor::text,
                    'version',r.version) ORDER BY r.bucket_id) FROM count_result r WHERE r.org_id=s.org_id AND r.scope_id=s.id
            ),'[]')) ORDER BY s.id) FROM count_scope s WHERE s.org_id=d.org_id AND s.count_doc_id=d.id))
    FROM stock_doc d WHERE d.org_id=tenant AND d.id=doc AND d.kind='count_adjust'
$$;
CREATE FUNCTION guard_count_result() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE state text; scope_state text;
BEGIN
    IF TG_OP='DELETE' THEN RAISE EXCEPTION 'Count observations are retained' USING ERRCODE='23514'; END IF;
    SELECT d.status,s.state INTO STRICT state,scope_state FROM count_scope s JOIN stock_doc d ON (d.org_id,d.id)=(s.org_id,s.count_doc_id)
        WHERE s.org_id=NEW.org_id AND s.id=NEW.scope_id FOR UPDATE OF d;
    IF scope_state<>'frozen' OR (TG_OP='INSERT' AND state<>'draft') OR
        (TG_OP='UPDATE' AND ((NEW.org_id,NEW.scope_id,NEW.bucket_id,NEW.warehouse_id,NEW.sku_id,NEW.lot_id,NEW.book_qty)
         IS DISTINCT FROM (OLD.org_id,OLD.scope_id,OLD.bucket_id,OLD.warehouse_id,OLD.sku_id,OLD.lot_id,OLD.book_qty) OR NOT (
         (state='draft' AND NEW.adjustment_line_id IS NULL) OR
         (state='submitted' AND (to_jsonb(NEW)-'estimated_value_minor')=(to_jsonb(OLD)-'estimated_value_minor')) OR
         (state='approved' AND OLD.adjustment_line_id IS NULL AND NEW.adjustment_line_id IS NOT NULL AND
            (to_jsonb(NEW)-'adjustment_line_id')=(to_jsonb(OLD)-'adjustment_line_id'))))) THEN
        RAISE EXCEPTION 'Count book snapshot or approved observation is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER count_result_history BEFORE INSERT OR UPDATE OR DELETE ON count_result FOR EACH ROW EXECUTE FUNCTION guard_count_result();

CREATE FUNCTION check_count_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE doc stock_doc%ROWTYPE;
BEGIN
    SELECT * INTO STRICT doc FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id;
    IF doc.kind<>'count_adjust' THEN RETURN NULL; END IF;
    IF NOT EXISTS(SELECT FROM stock_doc_approval_history h WHERE h.org_id=doc.org_id AND h.doc_id=doc.id AND h.action='approve'
        AND h.doc_version=doc.version-1 AND h.actor_id=doc.approved_by AND h.reviewed_content=count_review_content(doc.org_id,doc.id))
      OR EXISTS(SELECT FROM count_scope WHERE org_id=doc.org_id AND count_doc_id=doc.id AND state<>'released')
      OR NOT EXISTS(SELECT FROM stock_entry WHERE org_id=doc.org_id AND posting_id=NEW.id)
      OR EXISTS(SELECT FROM count_scope s JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
        LEFT JOIN stock_entry e ON e.org_id=r.org_id AND e.posting_id=NEW.id AND e.doc_line_id=r.adjustment_line_id AND e.leg_no=1
        WHERE s.org_id=doc.org_id AND s.count_doc_id=doc.id AND (r.actual_qty IS NULL OR (r.actual_qty<>r.book_qty AND
            (e.bucket_id IS DISTINCT FROM r.bucket_id OR e.delta_qty IS DISTINCT FROM r.actual_qty-r.book_qty))))
      OR EXISTS(SELECT FROM stock_entry e WHERE e.org_id=doc.org_id AND e.posting_id=NEW.id AND (e.leg_no<>1 OR NOT EXISTS(
        SELECT FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id) WHERE r.org_id=e.org_id
        AND s.count_doc_id=doc.id AND r.adjustment_line_id=e.doc_line_id AND r.actual_qty<>r.book_qty))) THEN
        RAISE EXCEPTION 'Count posting does not match the reviewed differences' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER count_posting_integrity AFTER INSERT OR UPDATE ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_count_posting();

CREATE FUNCTION count_participated(tenant uuid, doc uuid, person uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT EXISTS(SELECT FROM stock_doc_approval_history WHERE org_id=tenant AND doc_id=doc AND action='submit' AND actor_id=person)
        OR EXISTS(SELECT FROM count_scope s LEFT JOIN count_result r ON (s.org_id,s.id)=(r.org_id,r.scope_id)
            WHERE s.org_id=tenant AND s.count_doc_id=doc AND (s.empty_checked_by=person OR r.counted_by=person))
        OR EXISTS(SELECT FROM audit_event WHERE org_id=tenant AND resource_id=doc AND actor_ref=person::text
            AND action IN ('count.record','count.discover','count.submit'))
$$;
