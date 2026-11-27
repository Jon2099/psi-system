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

-- A historical rejection retains its own reply and due date after a later resubmission.
CREATE FUNCTION psi_trade_observation(tenant uuid, posting uuid, version_no bigint)
RETURNS jsonb LANGUAGE sql STABLE AS $$
SELECT jsonb_build_object('org_id',t.org_id,'posting_id',t.posting_id,'aggregate_version',o.aggregate_version,
           'status',CASE WHEN o.aggregate_version=t.aggregate_version THEN t.finance_status
             WHEN r.event_type='FinanceEntryRejected.v1' THEN 'needs_review'
             WHEN r.event_type='FinanceEntryPosted.v1' THEN 'booked' ELSE 'pending' END,
           'source_event_id',o.event_id,'receipt_event_id',CASE WHEN o.aggregate_version=t.aggregate_version
             THEN t.finance_reply_event_id ELSE r.event_id END,
           'submitted_payload_json',coalesce(o.payload,archive.payload)::text,
           'business_date',d.business_date,'receipt_kind',r.event_type,'receipt_payload_json',coalesce(r.payload,ra.payload)::text,
           'lines',l.lines,'line_count',l.line_count,'total_minor',l.total_minor)
FROM stock_doc d JOIN trade_posting t ON (t.org_id,t.doc_id)=(d.org_id,d.id)
JOIN outbox o ON (o.org_id,o.aggregate_id,o.aggregate_version)=(t.org_id,t.posting_id,version_no)
  AND o.destination='finance' AND o.event_type='TradePosted.v1'
LEFT JOIN psi_archive.outbox archive ON (archive.org_id,archive.event_id)=(o.org_id,o.event_id)
LEFT JOIN consumer_inbox r ON r.org_id=o.org_id AND r.producer='finance'
  AND (r.aggregate_id,r.aggregate_version,r.status)=(o.aggregate_id,o.aggregate_version,'applied')
LEFT JOIN psi_archive.consumer_inbox ra ON (ra.producer,ra.event_id)=(r.producer,r.event_id)
CROSS JOIN LATERAL (
    SELECT count(*) AS line_count,coalesce(sum(x.amount_minor),0)::text AS total_minor,
           coalesce(jsonb_agg(jsonb_build_object(
             'doc_id',x.doc_id,'line_id',x.doc_line_id,'order_line_id',coalesce(x.sales_line_id,x.purchase_line_id),
             'original_line_id',x.original_line_id,'entry_id',CASE WHEN o.aggregate_version=t.aggregate_version THEN x.finance_entry_id END,'partner_id',t.partner_id,
             'currency',t.currency,'entry_type',t.trade_type,'amount_minor',x.amount_minor::text,'cost_minor',x.cost_minor::text,
             'due_on',CASE WHEN o.aggregate_version=t.aggregate_version THEN t.due_on::text ELSE coalesce(o.payload,archive.payload)->>'due_on' END,'base_qty',x.base_qty::text,'net_price_per_base',x.net_price_per_base::text)
             ORDER BY x.doc_line_id),'[]') AS lines
    FROM trade_line x WHERE (x.org_id,x.posting_id)=(t.org_id,t.posting_id)
) l
WHERE (t.org_id,t.posting_id)=(tenant,posting)
$$;
