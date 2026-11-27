CREATE TABLE finance_member (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, issuer, subject)
);
CREATE INDEX finance_member_identity ON finance_member (issuer, subject, org_id) WHERE enabled;

CREATE TABLE finance_role (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('cashier','approver','allocator','viewer','reconciler','admin')),
    PRIMARY KEY (org_id, member_id, role),
    FOREIGN KEY (org_id, member_id) REFERENCES finance_member
);

CREATE TABLE finance_command (
    org_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    operation text NOT NULL,
    idempotency_key text NOT NULL,
    request_hash bytea NOT NULL,
    response_status integer,
    response jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, actor_id, operation, idempotency_key),
    FOREIGN KEY (org_id, actor_id) REFERENCES finance_member,
    CHECK ((response_status IS NULL) = (response IS NULL))
);

CREATE TABLE finance_audit (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    actor_member_id uuid,
    action text NOT NULL,
    subject_id uuid,
    details jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (id, occurred_at)
) PARTITION BY RANGE (occurred_at);
CREATE TABLE finance_audit_default PARTITION OF finance_audit DEFAULT;
CREATE INDEX finance_audit_subject ON finance_audit (org_id, subject_id, occurred_at DESC, id DESC);

CREATE TABLE clearing_item (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('trade','funds')),
    partner_id uuid NOT NULL,
    book text NOT NULL CHECK (book IN ('customer','supplier')),
    side text NOT NULL CHECK (side IN ('debit','credit')),
    currency text NOT NULL CHECK (currency = 'CNY'),
    amount_minor bigint NOT NULL CHECK (amount_minor >= 0),
    applied_minor bigint NOT NULL DEFAULT 0 CHECK (applied_minor >= 0),
    held_minor bigint NOT NULL DEFAULT 0 CHECK (held_minor >= 0),
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    booked_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, id, kind, partner_id, book, currency, side),
    CHECK (applied_minor <= amount_minor AND held_minor <= amount_minor - applied_minor)
);
CREATE INDEX clearing_item_partner ON clearing_item (org_id, partner_id, book, id);

CREATE FUNCTION apply_item_delta(p_org uuid, p_id uuid, p_version bigint, p_applied bigint, p_held bigint)
RETURNS clearing_item LANGUAGE sql SET search_path = pg_catalog, public AS $$
    UPDATE public.clearing_item SET applied_minor = applied_minor + p_applied,
        held_minor = held_minor + p_held, version = version + 1
    WHERE org_id = p_org AND id = p_id AND version = p_version
    RETURNING *
$$;

CREATE TABLE open_item (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    source_system text NOT NULL CHECK (source_system IN ('psi','opening')),
    posting_id uuid NOT NULL,
    doc_id uuid NOT NULL,
    line_id uuid NOT NULL,
    order_line_id uuid,
    entry_type text NOT NULL CHECK (entry_type IN ('shipment','receipt','sales_return','purchase_return','reversal','opening')),
    original_item_id uuid,
    due_on date,
    cost_minor bigint NOT NULL DEFAULT 0 CHECK (cost_minor >= 0),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, id) REFERENCES clearing_item,
    FOREIGN KEY (org_id, original_item_id) REFERENCES open_item,
    UNIQUE (org_id, source_system, posting_id, line_id, entry_type),
    UNIQUE (org_id, source_system, line_id)
);
CREATE INDEX open_item_posting ON open_item (org_id, posting_id, id);
CREATE INDEX open_item_original ON open_item (org_id, original_item_id) WHERE original_item_id IS NOT NULL;

CREATE TABLE bank_account (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('bank','cash')),
    currency text NOT NULL CHECK (currency = 'CNY'),
    account_name text NOT NULL,
    account_no_token text,
    bank_name text,
    opened_on date NOT NULL,
    closed_on date,
    closed_by uuid,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id),
    CHECK (kind = 'cash' OR account_no_token IS NOT NULL),
    CHECK (closed_on IS NULL OR closed_on >= opened_on),
    CHECK ((closed_on IS NULL) = (closed_by IS NULL))
);

CREATE TABLE bank_flow (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    bank_account_id uuid NOT NULL,
    bank_reference text NOT NULL,
    bank_business_date date NOT NULL,
    currency text NOT NULL CHECK (currency = 'CNY'),
    signed_minor bigint NOT NULL CHECK (signed_minor <> 0),
    evidence_ref text NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('direct','channel_batch')),
    request_hash bytea NOT NULL,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, bank_account_id) REFERENCES bank_account,
    UNIQUE (org_id, bank_account_id, bank_reference),
    UNIQUE (org_id, id, purpose)
);

CREATE TABLE payee_account (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    partner_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('pending','verified','disabled')),
    snapshot jsonb NOT NULL,
    changed_by uuid NOT NULL,
    verified_by uuid,
    verified_at timestamptz,
    cooling_until timestamptz NOT NULL,
    version bigint NOT NULL DEFAULT 1,
    PRIMARY KEY (org_id, id),
    CHECK (status <> 'verified' OR (verified_by IS NOT NULL AND verified_at IS NOT NULL AND verified_by <> changed_by))
);
CREATE INDEX payee_account_token ON payee_account (org_id, (snapshot->>'account_no_token'))
    WHERE status <> 'disabled';

CREATE TABLE payee_account_change (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    payee_id uuid,
    change_kind text NOT NULL CHECK (change_kind IN ('create','update','disable')),
    expected_payee_version bigint,
    new_snapshot jsonb,
    evidence_ref text NOT NULL,
    reason text NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','applied','rejected')),
    requested_by uuid NOT NULL,
    reviewed_by uuid,
    reviewed_at timestamptz,
    reject_reason text,
    applied_version bigint,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, payee_id) REFERENCES payee_account,
    CHECK (reviewed_by IS NULL OR reviewed_by <> requested_by),
    CHECK (change_kind = 'create' OR (payee_id IS NOT NULL AND expected_payee_version > 0)),
    CHECK (change_kind <> 'create' OR (expected_payee_version IS NULL AND ((status = 'applied') = (payee_id IS NOT NULL))))
);

CREATE TABLE fund_instruction (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    partner_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('collection','payout','refund')),
    currency text NOT NULL CHECK (currency = 'CNY'),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    merchant_id uuid NOT NULL,
    counterparty_ref text NOT NULL,
    original_payment_id uuid,
    refund_reason text,
    payee_account_id uuid,
    payee_version bigint,
    payee_snapshot jsonb,
    retry_root_id uuid NOT NULL,
    retry_of uuid,
    status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft','approved','processing','unknown','review','succeeded','failed','rejected')),
    requested_by uuid NOT NULL,
    approved_by uuid,
    approved_at timestamptz,
    rejected_by uuid,
    rejected_at timestamptz,
    reject_reason text,
    failure_code text,
    failed_at timestamptz,
    review_reason text,
    operation_id uuid,
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, id, retry_root_id),
    UNIQUE (org_id, operation_id),
    FOREIGN KEY (org_id, payee_account_id) REFERENCES payee_account,
    FOREIGN KEY (org_id, retry_of, retry_root_id) REFERENCES fund_instruction (org_id, id, retry_root_id),
    FOREIGN KEY (org_id, requested_by) REFERENCES finance_member,
    FOREIGN KEY (org_id, approved_by) REFERENCES finance_member,
    FOREIGN KEY (org_id, rejected_by) REFERENCES finance_member,
    CHECK ((retry_of IS NULL) = (id = retry_root_id) AND retry_of IS DISTINCT FROM id),
    CHECK ((kind = 'refund') = (original_payment_id IS NOT NULL)),
    CHECK (kind <> 'refund' OR nullif(btrim(refund_reason),'') IS NOT NULL),
    CHECK ((payee_account_id IS NOT NULL) = (kind = 'payout') AND (payee_version IS NOT NULL) = (kind = 'payout')),
    CHECK ((payee_snapshot IS NOT NULL) = (kind = 'payout' AND status NOT IN ('draft','rejected'))),
    CHECK ((approved_by IS NULL) = (status IN ('draft','rejected')) AND approved_by IS DISTINCT FROM requested_by),
    CHECK ((approved_by IS NULL) = (approved_at IS NULL)),
    CHECK ((status = 'rejected') = (rejected_by IS NOT NULL AND rejected_at IS NOT NULL AND reject_reason IS NOT NULL)),
    CHECK (rejected_by IS DISTINCT FROM requested_by),
    CHECK ((status = 'failed') = (failure_code IS NOT NULL AND failed_at IS NOT NULL)),
    CHECK (status <> 'succeeded' OR (operation_id IS NOT NULL AND failure_code IS NULL)),
    CHECK (status <> 'review' OR review_reason IS NOT NULL)
);
CREATE UNIQUE INDEX fund_instruction_one_live_retry ON fund_instruction (org_id, retry_root_id)
    WHERE status IN ('draft','approved','processing','unknown','review');
CREATE INDEX fund_instruction_chain ON fund_instruction (org_id, retry_root_id, status);

CREATE TABLE settlement (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    source text NOT NULL CHECK (source IN ('bank','cash','payment','reversal')),
    status text NOT NULL CHECK (status IN ('draft','posted','reversed','rejected')),
    direction text NOT NULL CHECK (direction IN ('in','out')),
    bank_account_id uuid,
    bank_flow_id uuid,
    flow_purpose text GENERATED ALWAYS AS ('direct'::text) STORED,
    bank_reference text,
    bank_business_date date,
    evidence_ref text,
    counterparty_name text,
    counterparty_last_four text,
    instruction_id uuid,
    operation_id uuid,
    merchant_id uuid,
    simulated boolean NOT NULL DEFAULT false,
    registered_by uuid,
    reviewed_by uuid,
    reviewed_at timestamptz,
    review_note text,
    reversal_of uuid,
    original_version bigint,
    reversal_reason text,
    reversed_by uuid,
    reversed_at timestamptz,
    request_hash bytea,
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, id) REFERENCES clearing_item,
    FOREIGN KEY (org_id, bank_account_id) REFERENCES bank_account,
    FOREIGN KEY (org_id, bank_flow_id, flow_purpose) REFERENCES bank_flow (org_id,id,purpose),
    FOREIGN KEY (org_id, instruction_id) REFERENCES fund_instruction,
    FOREIGN KEY (org_id, reversal_of) REFERENCES settlement,
    UNIQUE (org_id, bank_flow_id),
    UNIQUE (org_id, instruction_id),
    UNIQUE (org_id, operation_id),
    CHECK ((source = 'bank') = (bank_flow_id IS NOT NULL)),
    CHECK ((source IN ('bank','cash')) = (bank_account_id IS NOT NULL AND bank_reference IS NOT NULL AND bank_business_date IS NOT NULL)),
    CHECK ((source = 'payment') = (instruction_id IS NOT NULL AND operation_id IS NOT NULL AND merchant_id IS NOT NULL)),
    CHECK (NOT simulated OR source = 'payment'),
    CHECK ((source = 'reversal') = (reversal_of IS NOT NULL AND original_version IS NOT NULL)),
    CHECK (reviewed_by IS NULL OR reviewed_by IS DISTINCT FROM registered_by)
);
CREATE UNIQUE INDEX settlement_cash_reference ON settlement (org_id, bank_account_id, bank_reference) WHERE source = 'cash';
CREATE UNIQUE INDEX settlement_active_reversal ON settlement (org_id, reversal_of) WHERE source = 'reversal' AND status IN ('draft','posted');
CREATE INDEX settlement_bank_date ON settlement (org_id, bank_business_date, id);

CREATE TABLE allocation (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    debit_item_id uuid NOT NULL,
    credit_item_id uuid NOT NULL,
    debit_kind text NOT NULL,
    credit_kind text NOT NULL,
    partner_id uuid NOT NULL,
    book text NOT NULL,
    currency text NOT NULL,
    debit_side text GENERATED ALWAYS AS ('debit'::text) STORED,
    credit_side text GENERATED ALWAYS AS ('credit'::text) STORED,
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    reverses_allocation_id uuid,
    reason text,
    operator_member_id uuid,
    booked_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, debit_item_id, debit_kind, partner_id, book, currency, debit_side)
        REFERENCES clearing_item (org_id, id, kind, partner_id, book, currency, side),
    FOREIGN KEY (org_id, credit_item_id, credit_kind, partner_id, book, currency, credit_side)
        REFERENCES clearing_item (org_id, id, kind, partner_id, book, currency, side),
    FOREIGN KEY (org_id, reverses_allocation_id) REFERENCES allocation,
    FOREIGN KEY (org_id, operator_member_id) REFERENCES finance_member,
    UNIQUE (org_id, reverses_allocation_id),
    CHECK (debit_item_id <> credit_item_id),
    CHECK ((reverses_allocation_id IS NULL AND NOT (debit_kind = 'funds' AND credit_kind = 'funds'))
           OR nullif(btrim(reason),'') IS NOT NULL)
);
CREATE INDEX allocation_debit ON allocation (org_id, debit_item_id, id);
CREATE INDEX allocation_credit ON allocation (org_id, credit_item_id, id);

CREATE FUNCTION check_allocation() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
DECLARE original public.allocation;
BEGIN
    PERFORM 1 FROM public.clearing_item WHERE org_id = NEW.org_id
        AND id IN (NEW.debit_item_id, NEW.credit_item_id) ORDER BY id FOR UPDATE;
    IF EXISTS (SELECT 1 FROM unnest(ARRAY[NEW.debit_item_id, NEW.credit_item_id],
        ARRAY[NEW.debit_kind, NEW.credit_kind]) AS e(id,kind)
        WHERE e.kind = 'funds' AND NOT EXISTS (
            SELECT 1 FROM public.settlement s WHERE s.org_id = NEW.org_id AND s.id = e.id
            AND s.status = 'posted' AND s.reversal_of IS NULL)) THEN
        RAISE EXCEPTION 'SETTLEMENT_NOT_POSTED' USING ERRCODE = '23514';
    END IF;
    IF NEW.reverses_allocation_id IS NOT NULL THEN
        SELECT * INTO STRICT original FROM public.allocation
            WHERE org_id = NEW.org_id AND id = NEW.reverses_allocation_id;
        IF original.reverses_allocation_id IS NOT NULL OR
            (NEW.debit_item_id, NEW.credit_item_id, NEW.amount_minor) IS DISTINCT FROM
            (original.debit_item_id, original.credit_item_id, original.amount_minor) THEN
            RAISE EXCEPTION 'INVALID_ALLOCATION_REVERSAL' USING ERRCODE = '23514';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER allocation_invariants BEFORE INSERT ON allocation FOR EACH ROW EXECUTE FUNCTION check_allocation();

CREATE TABLE instruction_hold (
    org_id uuid NOT NULL,
    instruction_id uuid NOT NULL,
    item_id uuid NOT NULL,
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    status text NOT NULL DEFAULT 'requested' CHECK (status IN ('requested','held','settled','released')),
    consumed_minor bigint NOT NULL DEFAULT 0 CHECK (consumed_minor >= 0),
    released_minor bigint NOT NULL DEFAULT 0 CHECK (released_minor >= 0),
    consumed_settlement_id uuid,
    PRIMARY KEY (org_id, instruction_id, item_id),
    FOREIGN KEY (org_id, instruction_id) REFERENCES fund_instruction,
    FOREIGN KEY (org_id, item_id) REFERENCES open_item,
    FOREIGN KEY (org_id, consumed_settlement_id) REFERENCES settlement,
    CHECK (consumed_minor <= amount_minor AND released_minor <= amount_minor - consumed_minor),
    CHECK ((consumed_minor > 0) = (consumed_settlement_id IS NOT NULL))
);
CREATE INDEX instruction_hold_item ON instruction_hold (org_id, item_id, instruction_id);

CREATE TABLE reversal_hold (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    request_id uuid NOT NULL,
    request_hash bytea NOT NULL,
    status text NOT NULL DEFAULT 'held' CHECK (status IN ('held','consumed','released','expired')),
    expires_at timestamptz NOT NULL DEFAULT now() + interval '24 hours',
    next_check_at timestamptz NOT NULL DEFAULT now(),
    released_by text,
    released_at timestamptz,
    release_reason text,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, request_id)
);
CREATE TABLE reversal_hold_line (
    org_id uuid NOT NULL,
    hold_id uuid NOT NULL,
    item_id uuid NOT NULL,
    active boolean NOT NULL DEFAULT true,
    PRIMARY KEY (org_id, hold_id, item_id),
    FOREIGN KEY (org_id, hold_id) REFERENCES reversal_hold,
    FOREIGN KEY (org_id, item_id) REFERENCES open_item
);
CREATE UNIQUE INDEX reversal_hold_one_active ON reversal_hold_line (org_id, item_id) WHERE active;

CREATE TABLE finance_inbox (
    producer text NOT NULL,
    event_id uuid NOT NULL,
    org_id uuid NOT NULL,
    aggregate_id uuid NOT NULL,
    aggregate_version bigint NOT NULL CHECK (aggregate_version > 0),
    envelope jsonb NOT NULL,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','applied','dead')),
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    lease_id uuid,
    lease_until timestamptz,
    dead_at timestamptz,
    dead_reason text,
    PRIMARY KEY (producer, event_id),
    UNIQUE (producer, org_id, aggregate_id, aggregate_version)
);
CREATE INDEX finance_inbox_due ON finance_inbox (next_attempt_at, producer, event_id) WHERE status = 'pending';
CREATE TABLE finance_inbox_progress (
    producer text NOT NULL,
    org_id uuid NOT NULL,
    aggregate_id uuid NOT NULL,
    applied_version bigint NOT NULL CHECK (applied_version > 0),
    PRIMARY KEY (producer, org_id, aggregate_id)
);
CREATE TABLE finance_outbox (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    destination text NOT NULL,
    aggregate_id uuid NOT NULL,
    aggregate_version bigint NOT NULL CHECK (aggregate_version > 0),
    kind text NOT NULL,
    payload jsonb NOT NULL,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    lease_id uuid,
    lease_until timestamptz,
    PRIMARY KEY (org_id, event_id),
    UNIQUE (destination, org_id, aggregate_id, aggregate_version)
);
CREATE INDEX finance_outbox_due ON finance_outbox (destination, next_attempt_at, event_id) WHERE delivered_at IS NULL;

CREATE TABLE reconciliation_difference (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    statement_date date NOT NULL,
    source text NOT NULL,
    channel_ref text,
    reference text NOT NULL,
    currency text NOT NULL CHECK (currency = 'CNY'),
    reason_code text NOT NULL,
    reason text,
    expected_minor bigint,
    actual_minor bigint,
    settlement_id uuid,
    instruction_id uuid,
    bank_flow_id uuid,
    allocation_id uuid,
    evidence_ref text,
    status text NOT NULL DEFAULT 'open' CHECK (status IN ('open','resolved')),
    resolution text,
    resolution_evidence_ref text,
    resolved_at timestamptz,
    resolved_by uuid,
    PRIMARY KEY (org_id, id),
    UNIQUE NULLS NOT DISTINCT (org_id, statement_date, source, channel_ref, reference, reason_code),
    FOREIGN KEY (org_id, settlement_id) REFERENCES settlement,
    FOREIGN KEY (org_id, instruction_id) REFERENCES fund_instruction,
    FOREIGN KEY (org_id, bank_flow_id) REFERENCES bank_flow,
    FOREIGN KEY (org_id, allocation_id) REFERENCES allocation,
    FOREIGN KEY (org_id, resolved_by) REFERENCES finance_member,
    CHECK ((status = 'resolved') = (resolution IS NOT NULL AND resolved_at IS NOT NULL AND resolved_by IS NOT NULL))
);
CREATE INDEX reconciliation_statement ON reconciliation_difference (org_id, statement_date, id);

CREATE TABLE finance_snapshot (
    org_id uuid NOT NULL,
    snapshot_id uuid NOT NULL,
    cutoff timestamptz NOT NULL,
    items jsonb NOT NULL,
    allocations jsonb NOT NULL,
    PRIMARY KEY (org_id, cutoff),
    UNIQUE (org_id, snapshot_id)
);
