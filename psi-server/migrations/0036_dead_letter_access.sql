CREATE INDEX outbox_dead_letter_review
    ON outbox_dead_letter(org_id,destination,status,last_failed_at DESC,event_id DESC);
CREATE INDEX inbox_dead_letter_review
    ON consumer_inbox(org_id,producer,dead_at DESC,event_id DESC) WHERE status='dead';

CREATE TABLE psi_archive.outbox_dead_letter (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    destination text NOT NULL,
    failed_at timestamptz NOT NULL,
    evidence jsonb NOT NULL,
    evidence_sha256 bytea NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,event_id,destination),
    FOREIGN KEY(org_id,event_id) REFERENCES outbox(org_id,event_id),
    CHECK ((evidence->>'org_id') IS NOT DISTINCT FROM org_id::text),
    CHECK ((evidence->>'event_id') IS NOT DISTINCT FROM event_id::text),
    CHECK ((evidence->>'destination') IS NOT DISTINCT FROM destination),
    CHECK (evidence_sha256=sha256(convert_to(evidence::text,'UTF8')))
);
CREATE TRIGGER archived_dead_letters_immutable BEFORE UPDATE OR DELETE ON psi_archive.outbox_dead_letter
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX dead_letter_archive_due ON outbox_dead_letter(replayed_at,org_id,event_id)
    WHERE status='replayed';
CREATE INDEX archived_dead_letter_review ON psi_archive.outbox_dead_letter
    (org_id,destination,failed_at DESC,event_id DESC);
