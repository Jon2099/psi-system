CREATE TABLE trade_scan_snapshot (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    window_start timestamptz NOT NULL,
    window_end timestamptz NOT NULL CHECK (window_end > window_start),
    read_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    source_watermark text NOT NULL DEFAULT pg_current_snapshot()::text,
    expires_at timestamptz NOT NULL DEFAULT (statement_timestamp() + interval '30 minutes')
);
CREATE INDEX trade_scan_expiry ON trade_scan_snapshot(expires_at);
CREATE TABLE trade_scan_row (
    snapshot_id uuid NOT NULL REFERENCES trade_scan_snapshot(id) ON DELETE CASCADE,
    position bigint NOT NULL CHECK (position > 0),
    cursor_id uuid NOT NULL DEFAULT gen_random_uuid(),
    body jsonb NOT NULL,
    UNIQUE (snapshot_id, cursor_id),
    PRIMARY KEY (snapshot_id, position)
);
CREATE INDEX finance_trade_received ON finance_inbox(org_id,received_at) WHERE producer='psi';
CREATE INDEX finance_trade_receipt_time ON finance_outbox(org_id,occurred_at) WHERE destination='psi';
CREATE INDEX finance_trade_booked ON clearing_item(org_id,booked_at) WHERE kind='trade';

-- A null generation addresses ledger entries with no corresponding booking receipt.
CREATE FUNCTION finance_trade_observation(tenant uuid, posting uuid, version_no bigint)
RETURNS jsonb LANGUAGE sql STABLE AS $$
SELECT jsonb_build_object('org_id',tenant::uuid,'posting_id',k.posting_id,'aggregate_version',k.version,
         'status',CASE WHEN k.version IS NULL THEN 'orphan_entries'
                       WHEN i.event_id IS NULL OR coalesce(i.envelope,ia.envelope) IS NULL THEN 'inconsistent'
                       WHEN r.event_id IS NULL AND i.status IN ('pending','dead') THEN i.status
                       WHEN i.status <> 'applied' OR coalesce(r.payload,ra.payload) IS NULL THEN 'inconsistent'
                       WHEN r.kind='FinanceEntryPosted.v1' THEN 'booked'
                       WHEN r.kind='FinanceEntryRejected.v1' THEN 'rejected'
                       ELSE 'inconsistent' END,
         'source_event_id',i.event_id,'received_at',i.received_at,'receipt_event_id',r.event_id,
         'receipt_at',r.occurred_at,'receipt_kind',r.kind,
         'submitted_payload_json',(coalesce(i.envelope,ia.envelope)->'payload')::text,
         'receipt_payload_json',coalesce(r.payload,ra.payload)::text,
         'line_count',l.line_count,'total_minor',l.total_minor,'lines',l.lines)
FROM (SELECT posting AS posting_id,version_no AS version) k
LEFT JOIN finance_inbox i ON i.producer='psi' AND (i.org_id,i.aggregate_id,i.aggregate_version)=(tenant,k.posting_id,k.version)
LEFT JOIN finance_archive.inbox ia USING(producer,event_id)
LEFT JOIN finance_outbox r ON r.destination='psi' AND (r.org_id,r.aggregate_id,r.aggregate_version)=(tenant,k.posting_id,k.version)
LEFT JOIN finance_archive.outbox ra ON (ra.org_id,ra.event_id)=(r.org_id,r.event_id)
CROSS JOIN LATERAL (
    SELECT count(*) AS line_count,coalesce(sum(c.amount_minor),0)::text AS total_minor,
           coalesce(jsonb_agg(jsonb_build_object('doc_id',o.doc_id,'line_id',o.line_id,'order_line_id',o.order_line_id,
             'original_line_id',orig.line_id,'entry_id',o.id,'partner_id',c.partner_id,'entry_type',o.entry_type,
             'currency',c.currency,'amount_minor',c.amount_minor::text,'cost_minor',o.cost_minor::text,
             'booked_at',c.booked_at,'due_on',o.due_on) ORDER BY o.line_id),'[]') AS lines
    FROM open_item o JOIN clearing_item c USING(org_id,id)
    LEFT JOIN open_item orig ON (orig.org_id,orig.id)=(o.org_id,o.original_item_id)
    WHERE o.org_id=tenant AND o.posting_id=k.posting_id AND o.source_system='psi'
      AND (k.version IS NULL OR r.kind='FinanceEntryPosted.v1')
) l
WHERE i.event_id IS NOT NULL OR r.event_id IS NOT NULL OR l.line_count>0
$$;

CREATE TABLE trade_scan_difference_evidence (
    org_id uuid NOT NULL,
    difference_id uuid NOT NULL,
    posting_id uuid NOT NULL,
    aggregate_version bigint,
    evidence jsonb NOT NULL,
    PRIMARY KEY(org_id,difference_id),
    FOREIGN KEY(org_id,difference_id) REFERENCES reconciliation_difference(org_id,id)
);
CREATE UNIQUE INDEX trade_scan_difference_identity ON reconciliation_difference(org_id,reference,reason_code,channel_ref)
    WHERE source='psi_trade_scan';

CREATE FUNCTION finance_preserve_trade_scan_evidence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'Trade scan evidence is immutable' USING ERRCODE='23514';
END
$$;
CREATE TRIGGER trade_scan_evidence_immutable BEFORE UPDATE OR DELETE ON trade_scan_difference_evidence
    FOR EACH ROW EXECUTE FUNCTION finance_preserve_trade_scan_evidence();
