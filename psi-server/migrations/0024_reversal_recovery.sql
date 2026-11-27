ALTER TABLE reversal_request ADD COLUMN next_attempt_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN lease_id uuid,
    ADD COLUMN lease_until timestamptz,
    ADD COLUMN acquire_unresolved boolean NOT NULL DEFAULT true,
    ADD COLUMN last_error text,
    ADD CONSTRAINT reversal_lease_pair CHECK ((lease_id IS NULL)=(lease_until IS NULL));
-- Existing requests can have a remote result that was never recorded locally.
CREATE INDEX reversal_due ON reversal_request(next_attempt_at,org_id,doc_id)
    WHERE state IN ('acquiring','cancelling');

CREATE FUNCTION protect_reversal_source() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE parent stock_doc%ROWTYPE;
BEGIN
    IF TG_OP = 'UPDATE' AND (to_jsonb(OLD)-'effective_posting_id')<>(to_jsonb(NEW)-'effective_posting_id') THEN
        RAISE EXCEPTION 'Reversal source identity is immutable' USING ERRCODE='23514';
    END IF;
    IF TG_OP='DELETE' THEN
        SELECT * INTO STRICT parent FROM stock_doc WHERE org_id=OLD.org_id AND id=OLD.doc_id FOR UPDATE;
    ELSE
        SELECT * INTO STRICT parent FROM stock_doc WHERE org_id=NEW.org_id AND id=NEW.doc_id FOR UPDATE;
    END IF;
    IF parent.kind='reversal' AND parent.status='draft' AND
       (TG_OP='DELETE' OR NEW.effective_posting_id IS NULL) AND
       (TG_OP='INSERT' OR OLD.effective_posting_id IS NULL) THEN
        IF TG_OP='DELETE' THEN RETURN OLD; END IF;
        RETURN NEW;
    END IF;
    IF TG_OP='UPDATE' AND parent.kind='reversal' AND parent.status='approved'
        AND OLD.effective_posting_id IS NULL AND EXISTS(SELECT FROM posting
            WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id AND id=NEW.effective_posting_id AND sealed_at IS NULL)
    THEN RETURN NEW; END IF;
    RAISE EXCEPTION 'Cannot modify a sealed reversal source' USING ERRCODE='23514';
END $$;
CREATE TRIGGER reversal_source_guard BEFORE INSERT OR UPDATE OR DELETE ON reversal_source
    FOR EACH ROW EXECUTE FUNCTION protect_reversal_source();
