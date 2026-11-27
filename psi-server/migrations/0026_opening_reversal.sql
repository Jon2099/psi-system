ALTER TABLE stock_doc ADD COLUMN opening_source_version bigint,
    ADD CHECK (opening_source_version IS NULL OR (kind='reversal' AND opening_source_version>0));

CREATE FUNCTION guard_reversal_header() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.kind='reversal' AND OLD.status<>NEW.status AND (
        NEW.version<>OLD.version+1 OR NOT CASE OLD.status
            WHEN 'draft' THEN NEW.status IN ('submitted','cancelled')
            WHEN 'submitted' THEN NEW.status IN ('draft','approved','cancelled')
            WHEN 'approved' THEN NEW.status IN ('posted','cancelled')
            ELSE false END) THEN
        RAISE EXCEPTION 'Invalid reversal status transition' USING ERRCODE='23514';
    END IF;
    IF OLD.kind='reversal' AND (NEW.opening_source_version IS DISTINCT FROM OLD.opening_source_version
        OR NEW.kind<>OLD.kind OR (OLD.status<>'draft' AND
          (to_jsonb(OLD)-ARRAY['version','status','approved_by']) IS DISTINCT FROM
          (to_jsonb(NEW)-ARRAY['version','status','approved_by']))) THEN
        RAISE EXCEPTION 'Reviewed reversal header is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER reversal_header_before_update BEFORE UPDATE ON stock_doc
    FOR EACH ROW EXECUTE FUNCTION guard_reversal_header();

CREATE FUNCTION check_opening_reversal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' THEN
        IF OLD.status='reversed' OR NEW.status<>'reversed' OR OLD.status<>'posted' OR NEW.version<>OLD.version+1
           OR (to_jsonb(OLD)-ARRAY['version','status','reversed_at','reversal_ref']) IS DISTINCT FROM
              (to_jsonb(NEW)-ARRAY['version','status','reversed_at','reversal_ref'])
           OR NOT EXISTS (SELECT FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
                JOIN reversal_source s ON (s.org_id,s.effective_posting_id)=(p.org_id,p.id)
                JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
                WHERE (p.org_id,p.id)=(NEW.org_id,NEW.reversal_ref) AND d.opening_source_version=OLD.version
                  AND orig.doc_id=OLD.stock_doc_id) THEN
            RAISE EXCEPTION 'Opening baseline requires a matching versioned reversal' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM reversal_source s JOIN stock_doc_line orig ON (orig.org_id,orig.id)=(s.org_id,s.original_line_id)
        JOIN opening_import i ON (i.org_id,i.stock_doc_id)=(orig.org_id,orig.doc_id)
        WHERE (s.org_id,s.effective_posting_id)=(NEW.org_id,NEW.id)
          AND (i.status<>'reversed' OR i.reversal_ref IS DISTINCT FROM NEW.id)) THEN
        RAISE EXCEPTION 'Opening reversal must release the import in the posting transaction' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER opening_reversal_batch AFTER UPDATE ON opening_import DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW WHEN (OLD.status IN ('posted','reversed') OR NEW.status='reversed') EXECUTE FUNCTION check_opening_reversal();
CREATE CONSTRAINT TRIGGER opening_reversal_posting AFTER INSERT ON posting DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_opening_reversal();
