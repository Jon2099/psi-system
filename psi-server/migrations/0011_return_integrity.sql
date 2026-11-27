ALTER TABLE return_source ADD COLUMN bucket_id uuid,
    ADD FOREIGN KEY (org_id,bucket_id,warehouse_id,sku_id,lot_id)
        REFERENCES stock_balance(org_id,id,warehouse_id,sku_id,lot_id);
-- Existing posted returns already record their physical bucket in their stock leg.
UPDATE return_source r SET bucket_id=e.bucket_id FROM stock_entry e
    WHERE e.org_id=r.org_id AND e.doc_line_id=r.doc_line_id AND e.leg_no=1;
CREATE TRIGGER return_source_history BEFORE INSERT OR UPDATE OR DELETE ON return_source
    FOR EACH ROW EXECUTE FUNCTION guard_receipt_source();

CREATE FUNCTION check_return_posting() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE kind text; inbound boolean;
BEGIN
    SELECT d.kind INTO STRICT kind FROM stock_doc d WHERE d.org_id=NEW.org_id AND d.id=NEW.doc_id;
    IF kind NOT IN ('sales_return','purchase_return') THEN RETURN NULL; END IF;
    inbound := kind='sales_return';
    IF NOT EXISTS(SELECT FROM stock_doc_line WHERE org_id=NEW.org_id AND doc_id=NEW.doc_id)
       OR EXISTS(SELECT FROM stock_doc_line l
          LEFT JOIN return_source r ON (r.org_id,r.doc_line_id)=(l.org_id,l.id)
          LEFT JOIN trade_line src ON (src.org_id,src.doc_line_id)=(l.org_id,r.original_line_id)
          LEFT JOIN trade_posting h ON (h.org_id,h.posting_id)=(src.org_id,src.posting_id)
          LEFT JOIN trade_line t ON (t.org_id,t.doc_line_id)=(l.org_id,l.id)
          LEFT JOIN trade_posting th ON (th.org_id,th.posting_id)=(t.org_id,t.posting_id)
          LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id,e.posting_id)=(l.org_id,l.id,NEW.id)
          WHERE l.org_id=NEW.org_id AND l.doc_id=NEW.doc_id AND (r.original_line_id IS NULL OR t.posting_id IS DISTINCT FROM NEW.id
             OR t.original_line_id IS DISTINCT FROM r.original_line_id OR t.base_qty<>l.base_qty
             OR (t.sales_line_id,t.purchase_line_id) IS DISTINCT FROM (src.sales_line_id,src.purchase_line_id)
             OR th.trade_type IS DISTINCT FROM kind OR th.partner_id IS DISTINCT FROM h.partner_id
             OR h.trade_type IS DISTINCT FROM CASE WHEN inbound THEN 'shipment' ELSE 'receipt' END
             OR e.id IS NULL OR e.leg_no<>1 OR e.bucket_id IS DISTINCT FROM r.bucket_id
             OR e.delta_qty<>CASE WHEN inbound THEN l.base_qty ELSE -l.base_qty END
             OR e.delta_value<>CASE WHEN inbound THEN t.cost_minor ELSE -t.cost_minor END
             OR (inbound AND (e.quality NOT IN ('pending','quarantined') OR e.quality IS DISTINCT FROM l.target_quality))))
    THEN RAISE EXCEPTION 'Return must match the original trade and its physical stock leg' USING ERRCODE='23514'; END IF;
    RETURN NULL;
END
$$;
CREATE CONSTRAINT TRIGGER return_posting_check AFTER INSERT ON posting
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION check_return_posting();

-- Both operations lock the same original line before checking what remains in pending quality.
CREATE FUNCTION remaining_pending_qty(tenant uuid, source_line uuid) RETURNS numeric
LANGUAGE sql STABLE AS $$
    SELECT coalesce(sum(e.delta_qty),0) FROM stock_entry e
    WHERE e.org_id=tenant AND e.quality='pending'
      AND (e.doc_line_id=source_line OR e.doc_line_id IN (
          SELECT x.doc_line_id FROM inspection i JOIN inspection_disposition x
              ON (x.org_id,x.inspection_id)=(i.org_id,i.id)
              WHERE i.org_id=tenant AND i.source_stock_line_id=source_line
          UNION ALL
          SELECT r.doc_line_id FROM return_source r WHERE r.org_id=tenant AND r.original_line_id=source_line))
      AND NOT EXISTS(SELECT FROM reversal_source rev WHERE rev.org_id=e.org_id AND rev.original_line_id=e.doc_line_id
                     AND rev.effective_posting_id IS NOT NULL)
$$;
