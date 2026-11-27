CREATE TABLE bank_opening_balance (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    bank_account_id uuid NOT NULL,
    as_of date NOT NULL,
    currency text NOT NULL CHECK (currency = 'CNY'),
    amount_minor bigint NOT NULL,
    evidence_ref text NOT NULL,
    requested_by uuid NOT NULL,
    approved_by uuid,
    approved_at timestamptz,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft','approved','posted','reversed')),
    version bigint NOT NULL DEFAULT 1,
    reversal_of uuid,
    reversed_at timestamptz,
    reversal_reason text,
    PRIMARY KEY (org_id,id),
    FOREIGN KEY (org_id,bank_account_id) REFERENCES bank_account,
    FOREIGN KEY (org_id,reversal_of) REFERENCES bank_opening_balance,
    UNIQUE (org_id,reversal_of),
    CHECK (approved_by IS DISTINCT FROM requested_by),
    CHECK ((status = 'draft') = (approved_by IS NULL)),
    CHECK ((approved_by IS NULL) = (approved_at IS NULL)),
    CHECK ((status = 'reversed') = (reversed_at IS NOT NULL AND reversal_reason IS NOT NULL)),
    CHECK ((reversal_of IS NULL AND amount_minor >= 0) OR (reversal_of IS NOT NULL AND amount_minor <= 0))
);
CREATE UNIQUE INDEX bank_opening_posted ON bank_opening_balance (org_id,bank_account_id)
    WHERE status='posted' AND reversal_of IS NULL;

CREATE TABLE opening_import (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    book text NOT NULL CHECK (book IN ('customer','supplier')),
    cutoff date NOT NULL,
    source_ref text NOT NULL,
    lines jsonb NOT NULL,
    requested_by uuid NOT NULL,
    approved_by uuid,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft','validated','approved','posted')),
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id,id),
    CHECK (approved_by IS DISTINCT FROM requested_by),
    CHECK ((status IN ('approved','posted')) = (approved_by IS NOT NULL))
);
CREATE UNIQUE INDEX opening_import_posted ON opening_import (org_id,book) WHERE status='posted';

CREATE TABLE fund_fee (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    settlement_id uuid NOT NULL,
    fee_kind text NOT NULL,
    direction text NOT NULL CHECK (direction IN ('charge','refund')),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    currency text NOT NULL CHECK (currency = 'CNY'),
    statement_date date NOT NULL,
    evidence_ref text NOT NULL,
    source_line_key text NOT NULL,
    original_fee_id uuid,
    request_hash bytea NOT NULL,
    PRIMARY KEY (org_id,id),
    UNIQUE (org_id,settlement_id,source_line_key),
    UNIQUE (org_id,settlement_id,id),
    FOREIGN KEY (org_id,settlement_id) REFERENCES settlement,
    FOREIGN KEY (org_id,original_fee_id) REFERENCES fund_fee,
    CHECK ((direction='refund') = (original_fee_id IS NOT NULL))
);
CREATE INDEX fee_original ON fund_fee (org_id,original_fee_id) WHERE original_fee_id IS NOT NULL;

CREATE TABLE bank_match_line (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    bank_flow_id uuid NOT NULL,
    flow_purpose text GENERATED ALWAYS AS ('channel_batch'::text) STORED,
    merchant_ref uuid NOT NULL,
    batch_ref text NOT NULL,
    source_line_key text NOT NULL,
    settlement_id uuid NOT NULL,
    currency text NOT NULL CHECK (currency = 'CNY'),
    signed_minor bigint NOT NULL CHECK (signed_minor <> 0),
    fee_id uuid,
    PRIMARY KEY (org_id,id),
    UNIQUE (org_id,merchant_ref,batch_ref,source_line_key),
    FOREIGN KEY (org_id,bank_flow_id,flow_purpose) REFERENCES bank_flow (org_id,id,purpose),
    FOREIGN KEY (org_id,settlement_id) REFERENCES settlement,
    FOREIGN KEY (org_id,settlement_id,fee_id) REFERENCES fund_fee (org_id,settlement_id,id)
);
CREATE INDEX channel_match_settlement ON bank_match_line (org_id,settlement_id,fee_id);
CREATE INDEX channel_match_flow ON bank_match_line (org_id,bank_flow_id,id);
CREATE TABLE finance_target_ref (
    id uuid PRIMARY KEY,
    org_id uuid NOT NULL,
    caller_id uuid NOT NULL,
    target_id uuid NOT NULL,
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (org_id,caller_id) REFERENCES finance_member,
    FOREIGN KEY (org_id,target_id) REFERENCES finance_member
);
CREATE INDEX finance_target_ref_expiry ON finance_target_ref (expires_at);
