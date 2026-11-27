CREATE FUNCTION guard_custody_claim() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        IF NEW.claimed_line_id IS NOT NULL OR NEW.version<>1 THEN
            RAISE EXCEPTION 'New custody receipt must be unclaimed' USING ERRCODE='23514';
        END IF;
        RETURN NEW;
    END IF;
    IF TG_OP='DELETE' OR OLD.claimed_line_id IS NOT NULL OR NEW.claimed_line_id IS NULL
        OR NEW.version<>OLD.version+1 OR (to_jsonb(NEW)-'version'-'claimed_line_id')<>(to_jsonb(OLD)-'version'-'claimed_line_id')
        OR NOT EXISTS(SELECT FROM trade_line t JOIN trade_posting h ON (h.org_id,h.posting_id)=(t.org_id,t.posting_id)
            JOIN posting p ON (p.org_id,p.id)=(h.org_id,h.posting_id) WHERE t.org_id=NEW.org_id AND t.doc_line_id=NEW.claimed_line_id
            AND h.trade_type='sales_return' AND p.sealed_at IS NOT NULL)
    THEN RAISE EXCEPTION 'Custody receipt can only claim a posted sales return once' USING ERRCODE='23514'; END IF;
    RETURN NEW;
END
$$;
CREATE TRIGGER custody_claim_history BEFORE INSERT OR UPDATE OR DELETE ON unidentified_return
    FOR EACH ROW EXECUTE FUNCTION guard_custody_claim();
