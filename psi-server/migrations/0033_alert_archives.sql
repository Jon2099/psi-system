CREATE TABLE psi_archive.alert (
    org_id uuid NOT NULL REFERENCES organization(id),
    alert_id uuid NOT NULL,
    evidence jsonb NOT NULL,
    evidence_sha256 bytea NOT NULL,
    archived_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(org_id,alert_id),
    CHECK ((evidence->'alert'->>'org_id') IS NOT DISTINCT FROM org_id::text),
    CHECK ((evidence->'alert'->>'id') IS NOT DISTINCT FROM alert_id::text),
    CHECK (jsonb_typeof(evidence->'deliveries') IS NOT DISTINCT FROM 'array'),
    CHECK (evidence_sha256=sha256(convert_to(evidence::text,'UTF8')))
);
CREATE TRIGGER archived_alert_immutable BEFORE UPDATE OR DELETE ON psi_archive.alert
    FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change();
CREATE INDEX alert_archive_due ON alert(resolved_at,org_id,id) WHERE status='resolved';
CREATE INDEX alert_archive_delivery_check ON alert_delivery(org_id,alert_id)
    WHERE status IN ('pending','sending','failed','review');
