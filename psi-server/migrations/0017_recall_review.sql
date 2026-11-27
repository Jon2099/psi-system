-- A later, newly permitted shipment must not become part of a former recall.
CREATE TABLE recall_exposure (
    org_id uuid NOT NULL,
    case_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    shipment_line_id uuid NOT NULL,
    PRIMARY KEY (org_id,case_id,shipment_line_id),
    FOREIGN KEY (org_id,case_id,lot_id) REFERENCES recall_lot(org_id,case_id,lot_id),
    FOREIGN KEY (org_id,shipment_line_id) REFERENCES shipment_source(org_id,doc_line_id)
);
INSERT INTO recall_exposure
SELECT c.org_id,c.id,r.lot_id,s.id FROM recall_case c JOIN recall_lot r ON (r.org_id,r.case_id)=(c.org_id,c.id)
JOIN recall_shipment_progress s ON (s.org_id,s.lot_id)=(r.org_id,r.lot_id)
JOIN stock_doc_line l ON (l.org_id,l.id)=(s.org_id,s.id)
JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
WHERE c.status IN ('active','closed') AND
    (p.posted_at<=coalesce(c.activated_at,r.released_at,c.closed_at,'infinity'::timestamptz)
     OR EXISTS(SELECT FROM recall_contact n WHERE (n.org_id,n.case_id,n.shipment_line_id)=(c.org_id,c.id,s.id)));
CREATE TRIGGER recall_exposure_immutable BEFORE UPDATE OR DELETE ON recall_exposure
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();

CREATE VIEW recall_case_shipment AS
    SELECT e.case_id,s.* FROM recall_exposure e JOIN recall_shipment_progress s
        ON (s.org_id,s.id,s.lot_id)=(e.org_id,e.shipment_line_id,e.lot_id)
    UNION ALL
    SELECT c.id,s.* FROM recall_case c JOIN recall_lot r ON (r.org_id,r.case_id)=(c.org_id,c.id)
    JOIN recall_shipment_progress s ON (s.org_id,s.lot_id)=(r.org_id,r.lot_id) WHERE c.status='draft';

ALTER TABLE recall_contact ADD COLUMN outstanding_reason text,
    ADD COLUMN reviewed_outstanding qty CHECK (reviewed_outstanding>=0);

CREATE TABLE recall_review (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    case_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('close','release')),
    lot_id uuid,
    reason text NOT NULL CHECK (btrim(reason)<>''),
    evidence_ref text NOT NULL CHECK (btrim(evidence_ref)<>''),
    warehouse_ids uuid[] NOT NULL CHECK (cardinality(warehouse_ids)>0),
    snapshot jsonb NOT NULL CHECK (jsonb_typeof(snapshot)='object'),
    requested_by uuid NOT NULL,
    requested_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','approved','rejected','withdrawn')),
    decided_by uuid,
    decided_at timestamptz,
    decision_reason text,
    PRIMARY KEY (org_id,id),
    FOREIGN KEY (org_id,case_id) REFERENCES recall_case(org_id,id),
    FOREIGN KEY (org_id,case_id,lot_id) REFERENCES recall_lot(org_id,case_id,lot_id),
    FOREIGN KEY (org_id,requested_by) REFERENCES member(org_id,id),
    FOREIGN KEY (org_id,decided_by) REFERENCES member(org_id,id),
    CHECK ((kind='release')=(lot_id IS NOT NULL)),
    CHECK ((status='pending')=(decided_by IS NULL) AND (decided_by IS NULL)=(decided_at IS NULL)),
    CHECK (status='pending' OR (status='withdrawn')=(requested_by=decided_by)),
    CHECK (status NOT IN ('rejected','withdrawn') OR nullif(btrim(decision_reason),'') IS NOT NULL)
);
CREATE UNIQUE INDEX recall_pending_review ON recall_review (org_id,case_id,kind,lot_id) NULLS NOT DISTINCT WHERE status='pending';
CREATE INDEX recall_reviews_by_case ON recall_review (org_id,case_id,id);

CREATE FUNCTION protect_recall_review() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR OLD.status<>'pending' OR NEW.status='pending'
       OR (to_jsonb(NEW)-ARRAY['status','decided_by','decided_at','decision_reason'])
          IS DISTINCT FROM (to_jsonb(OLD)-ARRAY['status','decided_by','decided_at','decision_reason']) THEN
        RAISE EXCEPTION 'Recall review evidence or decision is immutable' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER recall_review_history BEFORE UPDATE OR DELETE ON recall_review FOR EACH ROW EXECUTE FUNCTION protect_recall_review();

CREATE VIEW recall_shipment_check AS
SELECT s.org_id,s.case_id,s.lot_id,s.id AS shipment_line_id,
    CASE WHEN n.notified_at IS NULL OR nullif(btrim(n.evidence_ref),'') IS NULL THEN 'notification_missing'
         WHEN s.outstanding_qty<0 THEN 'quantity_overrun'
         WHEN s.outstanding_qty>0 AND (nullif(btrim(n.outstanding_reason),'') IS NULL OR n.reviewed_outstanding IS DISTINCT FROM s.outstanding_qty)
            THEN 'outstanding_reason_missing'
         WHEN EXISTS(SELECT FROM effective_sales_return r WHERE (r.org_id,r.original_line_id)=(s.org_id,s.id)
             AND NOT EXISTS(SELECT FROM recall_disposition d WHERE (d.org_id,d.return_line_id,d.shipment_line_id,d.quantity)=
                 (r.org_id,r.doc_line_id,r.original_line_id,r.base_qty))) THEN 'return_evidence_missing'
    END AS issue
FROM recall_case_shipment s LEFT JOIN recall_contact n ON (n.org_id,n.case_id,n.shipment_line_id)=(s.org_id,s.case_id,s.id);
