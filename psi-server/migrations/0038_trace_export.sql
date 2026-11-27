ALTER TABLE member_capability DROP CONSTRAINT member_capability_capability_check,
    ADD CHECK (capability IN ('catalog.manage','opening.import','opening.approve',
        'opening.post','opening.read','recall.contact.read','trace.export'));

CREATE TABLE trace_export (
    org_id uuid NOT NULL,
    id uuid NOT NULL,
    member_id uuid NOT NULL,
    lot_id uuid NOT NULL,
    warehouse_ids uuid[] NOT NULL CHECK (cardinality(warehouse_ids)>0),
    include_cost boolean NOT NULL,
    include_contacts boolean NOT NULL,
    contact_cases uuid[],
    requested_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL CHECK (expires_at>requested_at),
    status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','running','ready','failed')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 3),
    retry_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease_id uuid,
    lease_until timestamptz,
    snapshot_at timestamptz,
    generated_at timestamptz,
    row_count bigint CHECK (row_count>=0),
    byte_count bigint CHECK (byte_count>0),
    sha256 bytea CHECK (octet_length(sha256)=32),
    object_etag text,
    error_code text,
    object_deleted_at timestamptz,
    PRIMARY KEY (org_id,id),
    FOREIGN KEY (org_id,member_id) REFERENCES member(org_id,id),
    FOREIGN KEY (org_id,lot_id) REFERENCES lot(org_id,id),
    CHECK ((status IN ('running','ready'))=(lease_id IS NOT NULL)),
    CHECK ((status='running')=(lease_until IS NOT NULL)),
    CHECK ((status='failed')=(error_code IS NOT NULL)),
    CHECK ((status='ready')=(snapshot_at IS NOT NULL AND generated_at IS NOT NULL AND
        row_count IS NOT NULL AND byte_count IS NOT NULL AND sha256 IS NOT NULL AND
        object_etag IS NOT NULL AND contact_cases IS NOT NULL)),
    CHECK (object_deleted_at IS NULL OR status='ready')
);
CREATE INDEX trace_export_claim ON trace_export (retry_at,id) WHERE status IN ('queued','running');
CREATE INDEX trace_export_cleanup ON trace_export (expires_at,id) WHERE status='ready' AND object_deleted_at IS NULL;
CREATE INDEX trace_export_quota ON trace_export (org_id,member_id,requested_at);
