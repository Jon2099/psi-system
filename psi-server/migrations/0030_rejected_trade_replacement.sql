CREATE TABLE rejected_trade_correction (
    org_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    original_posting_id uuid NOT NULL,
    original_version bigint NOT NULL CHECK(original_version>0),
    rejected_event_id uuid NOT NULL,
    proposal jsonb NOT NULL,
    warehouses uuid[] NOT NULL CHECK(cardinality(warehouses)>0),
    next_check_at timestamptz NOT NULL DEFAULT now(),
    attempt_id uuid,
    checked_at timestamptz,
    source_watermark text,
    proof_status text NOT NULL DEFAULT 'awaiting' CHECK(proof_status IN ('awaiting','unconfirmed','verified')),
    replacement_doc_id uuid,
    PRIMARY KEY(org_id,doc_id),
    UNIQUE(org_id,replacement_doc_id),
    FOREIGN KEY(org_id,doc_id) REFERENCES stock_doc(org_id,id),
    FOREIGN KEY(org_id,original_posting_id) REFERENCES trade_posting(org_id,posting_id),
    FOREIGN KEY(org_id,replacement_doc_id) REFERENCES stock_doc(org_id,id),
    CHECK(proof_status<>'verified' OR (checked_at IS NOT NULL AND source_watermark IS NOT NULL AND length(source_watermark)>0))
);
CREATE INDEX rejected_trade_due ON rejected_trade_correction(next_check_at,org_id,doc_id) WHERE proof_status<>'verified';

CREATE FUNCTION protect_rejected_trade_correction() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR (OLD.org_id,OLD.doc_id,OLD.original_posting_id,OLD.original_version,OLD.rejected_event_id,OLD.proposal,OLD.warehouses)
        IS DISTINCT FROM (NEW.org_id,NEW.doc_id,NEW.original_posting_id,NEW.original_version,NEW.rejected_event_id,NEW.proposal,NEW.warehouses)
        OR (OLD.proof_status='verified' AND (OLD.proof_status,OLD.checked_at,OLD.source_watermark)
            IS DISTINCT FROM (NEW.proof_status,NEW.checked_at,NEW.source_watermark))
        OR (OLD.replacement_doc_id IS NOT NULL AND NEW.replacement_doc_id IS DISTINCT FROM OLD.replacement_doc_id) THEN
        RAISE EXCEPTION 'Rejected trade correction evidence is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER rejected_trade_evidence BEFORE UPDATE OR DELETE ON rejected_trade_correction
    FOR EACH ROW EXECUTE FUNCTION protect_rejected_trade_correction();

CREATE VIEW current_psi_rejection AS
SELECT t.org_id,t.posting_id,t.aggregate_version,t.current_event_id,i.event_id AS rejection
FROM trade_posting t
JOIN consumer_inbox i ON (i.org_id,i.event_id,i.aggregate_id,i.aggregate_version)=
    (t.org_id,t.finance_reply_event_id,t.posting_id,t.aggregate_version)
JOIN consumer_inbox_progress p ON (p.org_id,p.producer,p.aggregate_id,p.applied_version)=
    (i.org_id,i.producer,i.aggregate_id,i.aggregate_version)
WHERE t.finance_status='needs_review' AND t.finance_reply_version=t.aggregate_version
  AND i.producer='finance' AND i.event_type='FinanceEntryRejected.v1' AND i.status='applied'
  AND NOT EXISTS(SELECT FROM trade_line l WHERE (l.org_id,l.posting_id)=(t.org_id,t.posting_id) AND l.finance_entry_id IS NOT NULL);

CREATE OR REPLACE FUNCTION check_reversal_posting() RETURNS trigger LANGUAGE plpgsql AS $$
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

    IF EXISTS(SELECT FROM rejected_trade_correction WHERE (org_id,doc_id)=(doc.org_id,doc.id)) THEN
        IF NOT EXISTS(SELECT FROM rejected_trade_correction c
            JOIN current_psi_rejection r ON (r.org_id,r.posting_id,r.aggregate_version,r.rejection)=
                (c.org_id,c.original_posting_id,c.original_version,c.rejected_event_id)
            JOIN trade_posting n ON (n.org_id,n.doc_id,n.supersedes_posting_id)=(c.org_id,c.replacement_doc_id,c.original_posting_id)
            JOIN posting p ON (p.org_id,p.id)=(n.org_id,n.posting_id)
            JOIN outbox e ON (e.org_id,e.aggregate_id,e.aggregate_version)=(n.org_id,n.posting_id,1)
            WHERE (c.org_id,c.doc_id,c.original_posting_id)=(doc.org_id,doc.id,source_id) AND c.proof_status='verified'
              AND p.sealed_at IS NOT NULL AND n.trade_type=c.proposal->'corrected'->>'kind'
              AND e.payload->>'supersedes_posting_id'=source_id::text AND n.aggregate_version=1
              AND e.payload->>'supersedes_rejection_id'=c.rejected_event_id::text
              AND e.payload->>'supersedes_version'=c.original_version::text)
            OR EXISTS(SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,NEW.id))
            OR EXISTS(SELECT FROM reversal_request WHERE (org_id,doc_id)=(doc.org_id,doc.id)) THEN
            RAISE EXCEPTION 'A verified rejected trade needs one linked replacement and an inventory-only inverse' USING ERRCODE='23514';
        END IF;
    ELSIF EXISTS (SELECT FROM trade_posting WHERE (org_id,posting_id)=(doc.org_id,source_id)) THEN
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

CREATE FUNCTION check_trade_successor() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.supersedes_posting_id IS NOT NULL AND NOT EXISTS (
        SELECT FROM rejected_trade_correction c JOIN posting p ON (p.org_id,p.doc_id)=(c.org_id,c.doc_id)
        WHERE (c.org_id,c.replacement_doc_id,c.original_posting_id)=(NEW.org_id,NEW.doc_id,NEW.supersedes_posting_id)
          AND c.proof_status='verified' AND p.sealed_at IS NOT NULL) THEN
        RAISE EXCEPTION 'Replacement must be committed with the approved inventory reversal' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER trade_successor_check AFTER INSERT OR UPDATE OF supersedes_posting_id ON trade_posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_trade_successor();

CREATE FUNCTION guard_replaced_trade() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.supersedes_posting_id IS DISTINCT FROM NEW.supersedes_posting_id OR
       (NEW IS DISTINCT FROM OLD AND EXISTS(SELECT FROM trade_posting n WHERE n.org_id=OLD.org_id AND n.supersedes_posting_id=OLD.posting_id)) THEN
        RAISE EXCEPTION 'Original rejected posting and replacement link are final' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER replaced_trade_history BEFORE UPDATE ON trade_posting
    FOR EACH ROW EXECUTE FUNCTION guard_replaced_trade();
