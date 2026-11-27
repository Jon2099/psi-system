-- An inbox generation, its terminal receipt, and its ledger can become visible in different windows.
WITH ledger_in_window AS (
    SELECT DISTINCT o.posting_id
    FROM clearing_item c JOIN open_item o USING(org_id,id)
    WHERE c.org_id=$2 AND c.kind='trade' AND o.source_system='psi'
      AND c.booked_at >= $3 AND c.booked_at < $4
), candidates(posting_id, version) AS (
    SELECT aggregate_id,aggregate_version FROM finance_inbox
    WHERE producer='psi' AND org_id=$2 AND received_at >= $3 AND received_at < $4
    UNION
    SELECT aggregate_id,aggregate_version FROM finance_outbox
    WHERE destination='psi' AND org_id=$2 AND occurred_at >= $3 AND occurred_at < $4
    UNION
    SELECT l.posting_id,r.aggregate_version FROM ledger_in_window l
    LEFT JOIN finance_outbox r ON r.org_id=$2 AND r.destination='psi'
      AND r.aggregate_id=l.posting_id AND r.kind='FinanceEntryPosted.v1'
)
INSERT INTO trade_scan_row(snapshot_id, position, body)
SELECT $1, row_number() OVER (ORDER BY k.posting_id,k.version NULLS LAST),
       finance_trade_observation($2,k.posting_id,k.version)
FROM candidates k
