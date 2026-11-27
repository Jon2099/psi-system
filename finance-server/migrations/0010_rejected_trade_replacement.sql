CREATE TABLE finance_trade_replacement (
    org_id uuid NOT NULL,
    original_posting_id uuid NOT NULL,
    replacement_posting_id uuid NOT NULL,
    original_version bigint NOT NULL CHECK (original_version>0),
    rejected_event_id uuid NOT NULL,
    PRIMARY KEY(org_id,original_posting_id),
    UNIQUE(org_id,replacement_posting_id),
    FOREIGN KEY(org_id,rejected_event_id) REFERENCES finance_outbox(org_id,event_id),
    CHECK(original_posting_id<>replacement_posting_id)
);

-- Preserve any already-booked legacy replacement, including archived source messages.
WITH previous AS (
    SELECT DISTINCT i.org_id,i.aggregate_id AS replacement,
        (coalesce(i.envelope,a.envelope)->'payload'->>'supersedes_posting_id')::uuid AS original
    FROM finance_inbox i LEFT JOIN finance_archive.inbox a USING(producer,event_id)
    JOIN finance_outbox r ON (r.org_id,r.aggregate_id,r.aggregate_version)=(i.org_id,i.aggregate_id,i.aggregate_version)
    WHERE i.producer='psi' AND r.destination='psi' AND r.kind='FinanceEntryPosted.v1'
)
INSERT INTO finance_trade_replacement
SELECT p.org_id,p.original,p.replacement,r.aggregate_version,r.event_id
FROM previous p JOIN LATERAL (
    SELECT aggregate_version,event_id FROM finance_outbox
    WHERE org_id=p.org_id AND aggregate_id=p.original AND destination='psi' AND kind='FinanceEntryRejected.v1'
    ORDER BY aggregate_version DESC LIMIT 1
) r ON true;

CREATE FUNCTION finance_current_rejection(tenant uuid, posting uuid)
RETURNS TABLE(version bigint, rejection uuid) LANGUAGE sql STABLE AS $$
    SELECT i.aggregate_version,o.event_id FROM finance_inbox i
    JOIN finance_inbox_progress p ON (p.producer,p.org_id,p.aggregate_id,p.applied_version)=
        (i.producer,i.org_id,i.aggregate_id,i.aggregate_version)
    JOIN finance_outbox o ON (o.org_id,o.aggregate_id,o.aggregate_version)=(i.org_id,i.aggregate_id,i.aggregate_version)
    WHERE i.org_id=tenant AND i.producer='psi' AND i.aggregate_id=posting AND i.status='applied'
      AND o.destination='psi' AND o.kind='FinanceEntryRejected.v1'
      AND NOT EXISTS(SELECT FROM finance_inbox n WHERE n.producer='psi' AND n.org_id=tenant
          AND n.aggregate_id=posting AND n.aggregate_version>i.aggregate_version)
      AND NOT EXISTS(SELECT FROM open_item WHERE org_id=tenant AND posting_id=posting AND source_system='psi')
      AND NOT EXISTS(SELECT FROM finance_outbox WHERE org_id=tenant AND aggregate_id=posting
          AND destination='psi' AND kind='FinanceEntryPosted.v1')
$$;

CREATE FUNCTION preserve_finance_replacement() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'A registered trade replacement is immutable' USING ERRCODE='23514';
END $$;
CREATE TRIGGER finance_replacement_history BEFORE UPDATE OR DELETE ON finance_trade_replacement
    FOR EACH ROW EXECUTE FUNCTION preserve_finance_replacement();
