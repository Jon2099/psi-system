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
