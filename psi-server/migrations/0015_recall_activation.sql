ALTER TABLE recall_case ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version > 0);

ALTER TABLE reservation_event DROP CONSTRAINT reservation_event_kind_check,
    ADD CHECK (kind IN ('allocate','release','ship','reverse','expire','realloc','recall'));

-- A system transit warehouse is visible through the dispatch endpoints.
CREATE VIEW lot_business_warehouse AS
    SELECT b.org_id,b.lot_id,b.warehouse_id FROM stock_balance b
    JOIN warehouse w ON (w.org_id,w.id)=(b.org_id,b.warehouse_id) AND NOT w.system_managed
    UNION
    SELECT t.org_id,t.lot_id,endpoint.id FROM transfer_line t
    JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
    JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
    CROSS JOIN LATERAL (VALUES(t.source_warehouse_id),(t.destination_warehouse_id)) endpoint(id);

CREATE INDEX transfer_by_lot ON transfer_line(org_id,lot_id);
CREATE INDEX recall_disposition_shipment ON recall_disposition(org_id,shipment_line_id);
