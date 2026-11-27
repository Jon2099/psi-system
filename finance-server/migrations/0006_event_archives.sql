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
