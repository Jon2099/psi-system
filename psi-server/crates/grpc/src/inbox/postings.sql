INSERT INTO trade_scan_row(snapshot_id, position, body)
SELECT $1, row_number() OVER (ORDER BY d.business_date,t.posting_id),
       psi_trade_observation(t.org_id,t.posting_id,t.aggregate_version)
FROM stock_doc d JOIN trade_posting t ON (t.org_id,t.doc_id)=(d.org_id,d.id)
WHERE d.org_id=$2 AND d.business_date>=($3::timestamptz AT TIME ZONE 'UTC')::date
    AND d.business_date<($4::timestamptz AT TIME ZONE 'UTC')::date
