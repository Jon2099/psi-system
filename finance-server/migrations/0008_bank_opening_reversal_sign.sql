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
