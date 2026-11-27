ALTER TABLE alert_delivery
    DROP CONSTRAINT alert_delivery_status_check,
    ADD CHECK(status IN ('pending','sending','sent','failed','review','stopped')),
    ADD COLUMN member_id uuid,
    ADD COLUMN route_hash text,
    ADD COLUMN notice jsonb,
    ADD COLUMN attempt_id uuid,
    ADD COLUMN lease_until timestamptz,
    ADD COLUMN next_attempt_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN first_attempt_at timestamptz,
    ADD COLUMN attempts_at_review integer NOT NULL DEFAULT 0 CHECK(attempts_at_review BETWEEN 0 AND attempts),
    ADD COLUMN uncertain boolean NOT NULL DEFAULT false,
    ADD FOREIGN KEY(org_id,member_id) REFERENCES member(org_id,id),
    ADD CHECK((attempt_id IS NULL)=(lease_until IS NULL)),
    ADD CHECK(status<>'sending' OR (channel<>'in_app' AND attempt_id IS NOT NULL AND notice IS NOT NULL));
CREATE INDEX alert_external_due ON alert_delivery(channel,next_attempt_at,org_id,alert_id)
    WHERE channel<>'in_app' AND status IN ('pending','failed','sending') AND notice IS NOT NULL;
