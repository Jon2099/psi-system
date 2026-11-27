CREATE SCHEMA psi_archive;
REVOKE ALL ON SCHEMA psi_archive FROM PUBLIC;

-- Match chrono's UTC RFC3339 representation (0, 3 or 6 fractional digits for PostgreSQL timestamps).
CREATE FUNCTION psi_event_digest(event uuid, event_type text, tenant uuid, aggregate uuid, version bigint,
    event_time timestamptz, correlation text, body jsonb) RETURNS bytea
LANGUAGE sql STABLE STRICT AS $$
    WITH stamped AS (SELECT event_time AT TIME ZONE 'UTC' AS utc), fraction AS (
        SELECT utc,to_char(utc,'US') AS us FROM stamped
    )
    SELECT sha256(convert_to(jsonb_build_object('event_id',event,'type',event_type,'org_id',tenant,
        'aggregate_id',aggregate,'aggregate_version',version,'occurred_at',to_char(utc,'YYYY-MM-DD"T"HH24:MI:SS') ||
            CASE WHEN us='000000' THEN '' WHEN right(us,3)='000' THEN '.'||left(us,3) ELSE '.'||us END ||'Z',
        'correlation_id',correlation,'payload',body)::text,'UTF8')) FROM fraction
$$;

CREATE TABLE psi_archive.outbox (
    org_id uuid NOT NULL,
    event_id uuid NOT NULL,
    payload jsonb NOT NULL,
    envelope_hash bytea NOT NULL CHECK (octet_length(envelope_hash)=32),
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,event_id),
    FOREIGN KEY(org_id,event_id) REFERENCES outbox(org_id,event_id)
);
CREATE TABLE psi_archive.consumer_inbox (
    producer text NOT NULL,
    event_id uuid NOT NULL,
    payload jsonb NOT NULL,
    envelope_hash bytea NOT NULL CHECK (octet_length(envelope_hash)=32),
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(producer,event_id),
    FOREIGN KEY(producer,event_id) REFERENCES consumer_inbox(producer,event_id)
);
CREATE TRIGGER archived_outbox_immutable BEFORE UPDATE OR DELETE ON psi_archive.outbox
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE TRIGGER archived_inbox_immutable BEFORE UPDATE OR DELETE ON psi_archive.consumer_inbox
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX outbox_archive_due ON outbox(delivered_at,event_id) WHERE delivered_at IS NOT NULL AND archived_at IS NULL;
CREATE INDEX inbox_archive_due ON consumer_inbox(processed_at,event_id) WHERE status IN ('applied','rejected') AND archived_at IS NULL;
