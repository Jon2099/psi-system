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

CREATE VIEW finance_open_read AS
SELECT o.org_id,o.id,jsonb_build_object(
    'item_id',o.id,'posting_id',o.posting_id,'doc_id',o.doc_id,'line_id',o.line_id,
    'order_line_id',o.order_line_id,'source_system',o.source_system,'entry_type',o.entry_type,
    'due_on',o.due_on,'original_item_id',o.original_item_id,'partner_id',i.partner_id,
    'book',i.book,'direction',i.side,'currency',i.currency,'original_minor',i.amount_minor::text,
    'applied_minor',i.applied_minor::text,'unapplied_minor',(i.amount_minor-i.applied_minor)::text,
    'held_minor',i.held_minor::text,'available_minor',(i.amount_minor-i.applied_minor-i.held_minor)::text,
    'version',i.version,'booked_at',i.booked_at) AS data
FROM open_item o JOIN clearing_item i USING(org_id,id);

CREATE VIEW finance_settlement_read AS
SELECT s.org_id,s.id,jsonb_build_object(
    'settlement_id',s.id,'item_id',s.id,'source',s.source,'status',s.status,'partner_id',i.partner_id,
    'book',i.book,'direction',s.direction,'currency',i.currency,'amount_minor',i.amount_minor::text,
    'applied_minor',i.applied_minor::text,'available_minor',CASE WHEN s.status='posted' AND s.reversal_of IS NULL
        THEN (i.amount_minor-i.applied_minor-i.held_minor)::text ELSE '0' END,
    'version',i.version,'booked_at',i.booked_at,'instruction_id',s.instruction_id,
    'bank_business_date',s.bank_business_date,'reviewed_by',s.reviewed_by,'reversal_of',s.reversal_of,
    'registered_by',s.registered_by,'simulated',s.simulated,'in_transit',
    coalesce(s.bank_business_date < (i.booked_at AT TIME ZONE 'Asia/Shanghai')::date,false),
    'bank_reference',s.bank_reference,'evidence_ref',s.evidence_ref) AS data
FROM settlement s JOIN clearing_item i USING(org_id,id);

CREATE VIEW finance_allocation_read AS
SELECT a.org_id,a.id,jsonb_build_object(
    'allocation_id',a.id,'debit_item_id',a.debit_item_id,'credit_item_id',a.credit_item_id,
    'amount_minor',a.amount_minor::text,'currency',a.currency,'book',a.book,'partner_id',a.partner_id,
    'direction',CASE WHEN a.reverses_allocation_id IS NULL THEN 'forward' ELSE 'reverse' END,
    'reverses_allocation_id',a.reverses_allocation_id,'booked_at',a.booked_at,'reason',a.reason,
    'debit',jsonb_build_object('kind',CASE WHEN a.debit_kind='trade' THEN 'open_item' ELSE 'settlement' END,'id',a.debit_item_id),
    'credit',jsonb_build_object('kind',CASE WHEN a.credit_kind='trade' THEN 'open_item' ELSE 'settlement' END,'id',a.credit_item_id)
) AS data FROM allocation a;

CREATE VIEW finance_instruction_read AS
SELECT f.org_id,f.id,jsonb_build_object(
    'instruction_id',f.id,'kind',f.kind,'status',f.status,'currency',f.currency,'amount_minor',f.amount_minor::text,
    'partner_id',f.partner_id,'merchant_id',f.merchant_id,'requested_by',f.requested_by,'approved_by',f.approved_by,
    'retry_root_id',f.retry_root_id,'retry_of',f.retry_of,'version',f.version,'failure_code',f.failure_code,
    'review_reason',f.review_reason,'original_payment_id',f.original_payment_id,'refund_reason',f.refund_reason,
    'payee_snapshot',f.payee_snapshot-'account_no_token','payee_account_id',f.payee_account_id,'payee_version',f.payee_version,
    'settlement_id',s.id,'operation_id',f.operation_id,'updated_at',f.updated_at) AS data
FROM fund_instruction f LEFT JOIN settlement s ON s.org_id=f.org_id AND s.instruction_id=f.id;

CREATE VIEW finance_difference_read AS
SELECT d.org_id,d.id,(to_jsonb(d)-'org_id'-'id') || jsonb_build_object(
    'difference_id',id,'expected_minor',expected_minor::text,'actual_minor',actual_minor::text,
    'difference_minor',(actual_minor::numeric-expected_minor::numeric)::text) AS data
FROM reconciliation_difference d;

CREATE VIEW finance_member_read AS
SELECT m.org_id,m.id,jsonb_build_object('org_id',m.org_id,'member_id',m.id,'issuer',m.issuer,'subject',m.subject,
    'enabled',m.enabled,'version',m.version,'roles',ARRAY(SELECT r.role FROM finance_role r
        WHERE r.org_id=m.org_id AND r.member_id=m.id ORDER BY r.role)) AS data FROM finance_member m;

CREATE VIEW finance_bank_read AS
SELECT b.org_id,b.id,(to_jsonb(b)-'org_id'-'id'-'account_no_token') || jsonb_build_object('bank_account_id',b.id) AS data
FROM bank_account b;

CREATE VIEW finance_payee_read AS
SELECT p.org_id,p.id,(to_jsonb(p)-'org_id'-'id'-'snapshot') ||
    (p.snapshot-'account_no_token') || jsonb_build_object('payee_account_id',p.id,
    'has_duplicate_token',EXISTS(SELECT 1 FROM payee_account other WHERE other.org_id=p.org_id AND other.id<>p.id
      AND other.snapshot->>'account_no_token'=p.snapshot->>'account_no_token' AND other.status<>'disabled')) AS data
FROM payee_account p;

CREATE TABLE finance_merchant_read (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    merchant_id uuid NOT NULL,
    PRIMARY KEY (org_id,member_id,merchant_id),
    FOREIGN KEY (org_id,member_id) REFERENCES finance_member
);

ALTER TABLE finance_command ADD CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    ADD CHECK (length(btrim(operation)) BETWEEN 1 AND 64);
ALTER TABLE finance_inbox ADD CHECK (length(btrim(producer)) BETWEEN 1 AND 64);
ALTER TABLE finance_outbox ADD CHECK (length(btrim(destination)) BETWEEN 1 AND 64);
ALTER TABLE bank_flow ADD CHECK (length(btrim(bank_reference)) BETWEEN 1 AND 128);
ALTER TABLE settlement ADD CHECK (bank_reference IS NULL OR length(btrim(bank_reference)) BETWEEN 1 AND 128);
ALTER TABLE bank_match_line
    ADD CHECK (length(btrim(batch_ref)) BETWEEN 1 AND 128),
    ADD CHECK (length(btrim(source_line_key)) BETWEEN 1 AND 128);
ALTER TABLE fund_fee ADD CHECK (length(btrim(source_line_key)) BETWEEN 1 AND 128);
ALTER TABLE fund_instruction ADD CHECK (length(btrim(counterparty_ref)) BETWEEN 1 AND 128);

CREATE INDEX finance_command_recorded ON finance_command (created_at);
CREATE INDEX finance_outbox_delivered ON finance_outbox (delivered_at) WHERE delivered_at IS NOT NULL;

CREATE FUNCTION prepare_finance_audit_partitions(base_date date)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, public AS $$
DECLARE
    start_date date = date_trunc('month', base_date)::date;
    stop_date date;
    partition_name text;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('finance-audit-partitions',0));
    FOR month_offset IN 0..3 LOOP
        stop_date := (start_date + interval '1 month')::date;
        partition_name := 'finance_audit_' || to_char(start_date, 'YYYY_MM');
        IF to_regclass('public.' || partition_name) IS NULL THEN
            EXECUTE format('CREATE TABLE public.%I PARTITION OF public.finance_audit FOR VALUES FROM (%L) TO (%L)',
                partition_name, start_date::text || 'T00:00:00Z', stop_date::text || 'T00:00:00Z');
        END IF;
        start_date := stop_date;
    END LOOP;
END;
$$;
REVOKE ALL ON FUNCTION prepare_finance_audit_partitions(date) FROM PUBLIC;
SELECT prepare_finance_audit_partitions((clock_timestamp() AT TIME ZONE 'UTC')::date);

ALTER TABLE opening_import
    ADD COLUMN source_hash bytea NOT NULL DEFAULT '\x',
    ADD COLUMN reversal_ref uuid,
    ADD COLUMN reversed_at timestamptz,
    ADD COLUMN reversal_reason text;
ALTER TABLE opening_import ALTER COLUMN source_hash DROP DEFAULT;
ALTER TABLE opening_import DROP CONSTRAINT opening_import_status_check,
    DROP CONSTRAINT opening_import_check1;
ALTER TABLE opening_import ADD CHECK (status IN ('draft','validated','approved','posted','reversed')),
    ADD CHECK ((status IN ('approved','posted','reversed')) = (approved_by IS NOT NULL)),
    ADD CHECK ((status='reversed')=(reversal_ref IS NOT NULL AND reversed_at IS NOT NULL AND reversal_reason IS NOT NULL));
CREATE UNIQUE INDEX opening_import_source_hash ON opening_import (org_id,book,source_hash) WHERE octet_length(source_hash)>0;

ALTER TABLE finance_inbox
    ADD COLUMN received_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN applied_at timestamptz,
    ADD COLUMN archived_at timestamptz,
    ADD COLUMN envelope_digest bytea;
UPDATE finance_inbox SET envelope_digest=sha256(convert_to(envelope::text,'UTF8')),
    applied_at=CASE WHEN status='applied' THEN now() END;
ALTER TABLE finance_inbox
    ALTER COLUMN envelope DROP NOT NULL,
    ALTER COLUMN envelope_digest SET NOT NULL,
    ADD CHECK ((envelope IS NULL) = (archived_at IS NOT NULL)),
    ADD CHECK (archived_at IS NULL OR status='applied');
CREATE INDEX finance_inbox_archivable ON finance_inbox(applied_at,event_id) WHERE status='applied' AND archived_at IS NULL;

ALTER TABLE finance_outbox ALTER COLUMN payload DROP NOT NULL,
    ADD COLUMN archived_at timestamptz,
    ADD CHECK ((payload IS NULL) = (archived_at IS NOT NULL)),
    ADD CHECK (archived_at IS NULL OR delivered_at IS NOT NULL);

CREATE SCHEMA finance_archive;
REVOKE ALL ON SCHEMA finance_archive FROM PUBLIC;
CREATE TABLE finance_archive.inbox (
    producer text NOT NULL,
    event_id uuid NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    envelope jsonb NOT NULL,
    PRIMARY KEY (producer,event_id),
    FOREIGN KEY (producer,event_id) REFERENCES finance_inbox
);
CREATE TABLE finance_archive.outbox (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    payload jsonb NOT NULL,
    PRIMARY KEY (org_id,event_id),
    FOREIGN KEY (org_id,event_id) REFERENCES finance_outbox
);

-- Close the schema gaps left by 0001/0003:
-- 1. bank opening balances record the account kind so bank overdrafts are allowed and cash is not.
-- 2. the outbox uniqueness includes the event kind, matching D7 in the design notes.

ALTER TABLE bank_account
    ADD CONSTRAINT bank_account_id_kind_key UNIQUE (org_id, id, kind);

ALTER TABLE bank_opening_balance
    ADD COLUMN account_kind text;

UPDATE bank_opening_balance o
SET account_kind = b.kind
FROM bank_account b
WHERE b.org_id = o.org_id AND b.id = o.bank_account_id;

ALTER TABLE bank_opening_balance
    ALTER COLUMN account_kind SET NOT NULL;

DO $$
DECLARE
    constraint_name text;
BEGIN
    FOR constraint_name IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'bank_opening_balance'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%amount_minor%'
    LOOP
        EXECUTE format('ALTER TABLE bank_opening_balance DROP CONSTRAINT %I', constraint_name);
    END LOOP;
END
$$;

ALTER TABLE bank_opening_balance
    ADD CONSTRAINT bank_opening_account_kind CHECK (account_kind IN ('bank', 'cash')),
    ADD CONSTRAINT bank_opening_sign CHECK (
        (reversal_of IS NULL AND (account_kind = 'bank' OR amount_minor >= 0))
        OR (reversal_of IS NOT NULL AND amount_minor <= 0)
    ),
    ADD FOREIGN KEY (org_id, bank_account_id, account_kind)
        REFERENCES bank_account (org_id, id, kind);

DO $$
DECLARE
    constraint_name text;
BEGIN
    FOR constraint_name IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'finance_outbox'::regclass
          AND contype = 'u'
    LOOP
        EXECUTE format('ALTER TABLE finance_outbox DROP CONSTRAINT %I', constraint_name);
    END LOOP;
END
$$;

ALTER TABLE finance_outbox
    ADD COLUMN created_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN last_error text,
    ADD COLUMN dead_at timestamptz,
    ADD COLUMN dead_reason text;

ALTER TABLE finance_outbox
    ADD CONSTRAINT finance_outbox_aggregate_event
        UNIQUE (destination, org_id, aggregate_id, aggregate_version, kind);

ALTER TABLE bank_opening_balance DROP CONSTRAINT bank_opening_sign;
ALTER TABLE bank_opening_balance ADD CONSTRAINT bank_opening_sign CHECK (
    account_kind='bank' OR (reversal_of IS NULL AND amount_minor>=0) OR (reversal_of IS NOT NULL AND amount_minor<=0)
);

CREATE FUNCTION check_bank_opening_reversal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.reversal_of IS NOT NULL THEN
        PERFORM 1 FROM bank_opening_balance original
        WHERE (original.org_id,original.id,original.bank_account_id,original.currency,original.as_of)
            =(NEW.org_id,NEW.reversal_of,NEW.bank_account_id,NEW.currency,NEW.as_of)
            AND original.reversal_of IS NULL AND original.amount_minor::numeric=-NEW.amount_minor::numeric
        FOR SHARE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'Opening reversal must offset the original account balance' USING ERRCODE='23514';
        END IF;
    END IF;
    IF TG_OP='UPDATE' AND EXISTS (SELECT FROM bank_opening_balance r WHERE (r.org_id,r.reversal_of)=(OLD.org_id,OLD.id)) THEN
        IF (NEW.org_id,NEW.id,NEW.bank_account_id,NEW.currency,NEW.as_of,NEW.amount_minor,NEW.reversal_of)
            IS DISTINCT FROM (OLD.org_id,OLD.id,OLD.bank_account_id,OLD.currency,OLD.as_of,OLD.amount_minor,OLD.reversal_of) THEN
            RAISE EXCEPTION 'Reversed opening evidence is immutable' USING ERRCODE='23514';
        END IF;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER verify_bank_opening_reversal BEFORE INSERT OR UPDATE OF org_id,id,bank_account_id,currency,as_of,amount_minor,reversal_of
    ON bank_opening_balance FOR EACH ROW EXECUTE FUNCTION check_bank_opening_reversal();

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

ALTER TABLE finance_snapshot ADD COLUMN settlements jsonb;
ALTER TABLE finance_snapshot ADD CHECK (settlements IS NULL OR jsonb_typeof(settlements) = 'array');

CREATE TABLE finance_history_stream (
    id uuid PRIMARY KEY,
    system_id text NOT NULL,
    database_oid oid NOT NULL,
    timeline integer NOT NULL CHECK (timeline > 0),
    slot_name name NOT NULL,
    covered_from timestamptz NOT NULL,
    baseline_lsn pg_lsn NOT NULL,
    applied_lsn pg_lsn NOT NULL CHECK (applied_lsn >= baseline_lsn),
    heartbeat_at timestamptz,
    heartbeat_lsn pg_lsn CHECK (heartbeat_lsn <= applied_lsn),
    retired_at timestamptz,
    UNIQUE (system_id, database_oid, timeline, slot_name),
    UNIQUE (id, timeline),
    CHECK ((heartbeat_at IS NULL) = (heartbeat_lsn IS NULL))
);
CREATE UNIQUE INDEX finance_history_one_active_stream ON finance_history_stream ((true))
    WHERE retired_at IS NULL;

CREATE TABLE finance_history_progress (
    stream_id uuid NOT NULL,
    timeline integer NOT NULL,
    org_id uuid NOT NULL,
    covered_from timestamptz NOT NULL,
    applied_lsn pg_lsn NOT NULL,
    heartbeat_at timestamptz,
    PRIMARY KEY (stream_id, timeline, org_id),
    FOREIGN KEY (stream_id, timeline) REFERENCES finance_history_stream (id, timeline)
);

CREATE TABLE finance_history_entry (
    org_id uuid NOT NULL,
    stream_id uuid NOT NULL,
    timeline integer NOT NULL,
    entry_kind text NOT NULL CHECK (entry_kind IN ('item', 'allocation')),
    entry_id uuid NOT NULL,
    committed_at timestamptz NOT NULL,
    end_lsn pg_lsn NOT NULL,
    is_baseline boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, stream_id, timeline, entry_kind, entry_id),
    FOREIGN KEY (stream_id, timeline, org_id) REFERENCES finance_history_progress
);
CREATE INDEX finance_history_by_cutoff ON finance_history_entry
    (org_id, stream_id, timeline, committed_at, end_lsn);

CREATE TABLE finance_history_settlement (
    org_id uuid NOT NULL,
    stream_id uuid NOT NULL,
    timeline integer NOT NULL,
    settlement_id uuid NOT NULL,
    end_lsn pg_lsn NOT NULL,
    committed_at timestamptz NOT NULL,
    status text NOT NULL CHECK (status IN ('draft', 'posted', 'reversed', 'rejected')),
    is_baseline boolean NOT NULL DEFAULT false,
    PRIMARY KEY (org_id, stream_id, timeline, settlement_id, end_lsn),
    FOREIGN KEY (stream_id, timeline, org_id) REFERENCES finance_history_progress
);

CREATE TABLE finance_history_heartbeat (id uuid PRIMARY KEY);

CREATE PUBLICATION finance_history_inserts FOR TABLE
    public.clearing_item (org_id, id),
    public.allocation (org_id, id),
    public.finance_history_heartbeat
    WITH (publish = 'insert');
CREATE PUBLICATION finance_history_settlements FOR TABLE public.settlement (org_id, id, status)
    WITH (publish = 'insert, update');

CREATE TABLE finance_history_cutoff (
    org_id uuid NOT NULL,
    cutoff timestamptz NOT NULL,
    snapshot_id uuid NOT NULL UNIQUE,
    stream_id uuid NOT NULL,
    timeline integer NOT NULL,
    through_lsn pg_lsn NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    PRIMARY KEY (org_id, cutoff),
    FOREIGN KEY (org_id, cutoff) REFERENCES finance_snapshot ON DELETE CASCADE,
    FOREIGN KEY (org_id, snapshot_id) REFERENCES finance_snapshot (org_id, snapshot_id) ON DELETE CASCADE,
    FOREIGN KEY (stream_id, timeline, org_id) REFERENCES finance_history_progress
);

CREATE FUNCTION finance_history_live_source()
RETURNS TABLE(id uuid, timeline integer, covered_from timestamptz, applied_lsn pg_lsn, heartbeat_at timestamptz, heartbeat_lsn pg_lsn)
LANGUAGE sql VOLATILE SET search_path = pg_catalog, public AS $$
    SELECT s.id,s.timeline,s.covered_from,s.applied_lsn,s.heartbeat_at,s.heartbeat_lsn
    FROM public.finance_history_stream s JOIN pg_replication_slots r ON r.slot_name=s.slot_name
    WHERE s.retired_at IS NULL AND r.database=current_database() AND r.plugin='pgoutput'
        AND NOT r.temporary AND r.wal_status IN ('reserved','extended')
        AND r.confirmed_flush_lsn<=s.applied_lsn
        AND s.timeline=CASE WHEN NOT pg_is_in_recovery()
            THEN ('x'||left(pg_walfile_name(pg_current_wal_insert_lsn()),8))::bit(32)::integer END
        AND s.system_id=(SELECT system_identifier::text FROM pg_control_system())
        AND s.database_oid=(SELECT oid FROM pg_database WHERE datname=current_database())
$$;

CREATE FUNCTION finance_history_allocation(
    p_org uuid,p_stream uuid,p_timeline integer,p_cutoff timestamptz,p_through pg_lsn
)
RETURNS SETOF public.allocation
LANGUAGE sql STABLE SET search_path = pg_catalog, public AS $$
    SELECT a.* FROM public.finance_history_entry e
    JOIN public.allocation a ON (a.org_id,a.id)=(e.org_id,e.entry_id)
    WHERE e.org_id=p_org AND e.stream_id=p_stream AND e.timeline=p_timeline
      AND e.entry_kind='allocation' AND e.end_lsn<=p_through
      AND e.committed_at<p_cutoff
$$;

CREATE FUNCTION finance_history_balances(
    p_org uuid,p_stream uuid,p_timeline integer,p_cutoff timestamptz,p_through pg_lsn
)
RETURNS TABLE(id uuid,applied numeric)
LANGUAGE sql STABLE SET search_path = pg_catalog, public AS $$
    SELECT side.id,sum(CASE WHEN a.reverses_allocation_id IS NULL THEN a.amount_minor ELSE -a.amount_minor END)
    FROM public.finance_history_allocation(p_org,p_stream,p_timeline,p_cutoff,p_through) a
    CROSS JOIN LATERAL (VALUES (a.debit_item_id),(a.credit_item_id)) side(id)
    GROUP BY side.id
$$;

CREATE FUNCTION finance_history_open_rows(
    p_org uuid,p_stream uuid,p_timeline integer,p_cutoff timestamptz,p_through pg_lsn
)
RETURNS TABLE(id uuid,data jsonb)
LANGUAGE sql STABLE SET search_path = pg_catalog, public AS $$
    SELECT o.id,(o.data-ARRAY['held_minor','available_minor','version']) || jsonb_build_object(
        'applied_minor',coalesce(b.applied,0)::text,
        'unapplied_minor',((o.data->>'original_minor')::numeric-coalesce(b.applied,0))::text)
    FROM public.finance_history_entry e JOIN public.finance_open_read o ON (o.org_id,o.id)=(e.org_id,e.entry_id)
    LEFT JOIN public.finance_history_balances(p_org,p_stream,p_timeline,p_cutoff,p_through) b ON b.id=o.id
    WHERE e.org_id=p_org AND e.stream_id=p_stream AND e.timeline=p_timeline
      AND e.entry_kind='item' AND e.end_lsn<=p_through
      AND e.committed_at<p_cutoff
$$;

CREATE FUNCTION finance_history_allocation_rows(
    p_org uuid,p_stream uuid,p_timeline integer,p_cutoff timestamptz,p_through pg_lsn
)
RETURNS TABLE(id uuid,data jsonb)
LANGUAGE sql STABLE SET search_path = pg_catalog, public AS $$
    SELECT r.id,r.data FROM public.finance_history_allocation(p_org,p_stream,p_timeline,p_cutoff,p_through) a
    JOIN public.finance_allocation_read r USING (org_id,id)
$$;

CREATE FUNCTION finance_history_settlement_rows(
    p_org uuid,p_stream uuid,p_timeline integer,p_cutoff timestamptz,p_through pg_lsn
)
RETURNS TABLE(id uuid,data jsonb)
LANGUAGE sql STABLE SET search_path = pg_catalog, public AS $$
    WITH status_at_cutoff AS (
        SELECT DISTINCT ON (settlement_id) settlement_id,status FROM public.finance_history_settlement
        WHERE org_id=p_org AND stream_id=p_stream AND timeline=p_timeline AND end_lsn<=p_through
          AND committed_at<p_cutoff
        ORDER BY settlement_id,end_lsn DESC
    )
    SELECT r.id,(r.data-ARRAY['bank_reference','evidence_ref','reviewed_by','registered_by',
        'available_minor','version','in_transit']) || jsonb_build_object(
        'status',s.status,'applied_minor',coalesce(b.applied,0)::text)
    FROM status_at_cutoff s JOIN public.finance_settlement_read r ON (r.org_id,r.id)=(p_org,s.settlement_id)
    LEFT JOIN public.finance_history_balances(p_org,p_stream,p_timeline,p_cutoff,p_through) b ON b.id=r.id
    WHERE s.status='posted'
$$;

ALTER TABLE finance_history_progress ADD COLUMN failed_lsn pg_lsn;
