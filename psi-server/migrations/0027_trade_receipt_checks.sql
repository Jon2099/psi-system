CREATE TABLE trade_receipt_check (
    org_id uuid NOT NULL,
    posting_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    event_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    next_check_at timestamptz NOT NULL,
    checked_at timestamptz,
    result text,
    evidence jsonb,
    PRIMARY KEY(org_id,posting_id,aggregate_version),
    FOREIGN KEY(org_id,posting_id,aggregate_version,event_id) REFERENCES outbox(org_id,aggregate_id,aggregate_version,event_id)
);
CREATE INDEX trade_awaiting_receipt ON trade_posting(org_id,posting_id) WHERE finance_status='pending';

CREATE TABLE trade_receipt_discrepancy (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    posting_id uuid NOT NULL,
    aggregate_version bigint NOT NULL,
    reason text NOT NULL,
    observed_at timestamptz NOT NULL DEFAULT now(),
    evidence_hash bytea NOT NULL,
    evidence jsonb NOT NULL,
    PRIMARY KEY(org_id,id),
    UNIQUE(org_id,posting_id,aggregate_version,reason,evidence_hash),
    FOREIGN KEY(org_id,posting_id,aggregate_version) REFERENCES trade_receipt_check(org_id,posting_id,aggregate_version)
);
CREATE TRIGGER receipt_discrepancy_immutable BEFORE UPDATE OR DELETE ON trade_receipt_discrepancy
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
