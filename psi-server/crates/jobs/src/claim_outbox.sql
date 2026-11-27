WITH next AS (
    SELECT o.org_id, o.event_id
    FROM outbox o
    WHERE o.destination = 'finance' AND o.delivered_at IS NULL AND o.dead_at IS NULL
      AND o.next_attempt_at <= now() AND (o.lease_until IS NULL OR o.lease_until <= now())
      AND NOT EXISTS (
          SELECT FROM outbox p WHERE (p.org_id, p.destination, p.aggregate_id) = (o.org_id, o.destination, o.aggregate_id)
            AND p.aggregate_version < o.aggregate_version AND p.delivered_at IS NULL
      )
      AND NOT EXISTS (
          SELECT FROM trade_line ret JOIN trade_line orig ON (orig.org_id,orig.doc_line_id)=(ret.org_id,ret.original_line_id)
          WHERE ret.org_id=o.org_id AND ret.posting_id=o.aggregate_id AND orig.finance_entry_id IS NULL
              AND o.event_type='TradePosted.v1' AND o.payload->>'trade_type' IN ('sales_return','purchase_return')
      )
    ORDER BY o.next_attempt_at, o.event_id LIMIT 1 FOR UPDATE OF o SKIP LOCKED
)
UPDATE outbox o SET lease_id = $1, lease_until = now() + interval '30 seconds', attempts = attempts + 1
FROM next WHERE (o.org_id, o.event_id) = (next.org_id, next.event_id)
RETURNING o.event_id, o.org_id, o.event_type, o.aggregate_id, o.aggregate_version, o.occurred_at,
          o.correlation_id, o.payload, o.attempts, o.lease_id
