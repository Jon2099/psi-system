CREATE TABLE finance_installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    mode text NOT NULL CHECK (mode IN ('standard','simulation'))
);
CREATE TABLE simulated_payment (
    org_id uuid NOT NULL,
    instruction_id uuid NOT NULL,
    merchant_id uuid NOT NULL,
    partner_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('collection','payout','refund')),
    currency text NOT NULL CHECK (currency = 'CNY'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    original_payment_id uuid,
    request_hash bytea NOT NULL,
    refund_minor bigint NOT NULL DEFAULT 0 CHECK (refund_minor BETWEEN 0 AND amount_minor),
    confirmed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (org_id, instruction_id),
    FOREIGN KEY (org_id, original_payment_id) REFERENCES simulated_payment,
    CHECK ((kind = 'refund') = (original_payment_id IS NOT NULL)),
    CHECK (kind = 'collection' OR refund_minor = 0)
);
CREATE INDEX simulated_payment_original ON simulated_payment (org_id, original_payment_id)
    WHERE original_payment_id IS NOT NULL;

CREATE TABLE finance_demo_credential (
    token_hash bytea PRIMARY KEY,
    org_id uuid NOT NULL,
    subject text NOT NULL
);
