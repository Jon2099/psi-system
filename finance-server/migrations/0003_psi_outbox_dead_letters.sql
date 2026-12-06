ALTER TABLE finance_outbox
    ADD CONSTRAINT finance_outbox_dead_state CHECK (
        (dead_at IS NULL AND dead_reason IS NULL) OR
        (dead_at IS NOT NULL AND dead_reason IS NOT NULL
         AND destination = 'psi' AND delivered_at IS NULL AND lease_id IS NULL
         AND attempts > 0 AND btrim(dead_reason) <> '')
    );

DROP INDEX finance_outbox_due;
CREATE INDEX finance_outbox_due ON finance_outbox (destination, next_attempt_at, event_id)
    WHERE delivered_at IS NULL AND dead_at IS NULL;
