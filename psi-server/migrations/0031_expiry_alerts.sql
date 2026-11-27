ALTER TABLE alert
    ADD COLUMN scope_warehouse_id uuid,
    ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK(version > 0),
    ADD COLUMN last_scan_id uuid,
    ADD FOREIGN KEY(org_id,scope_warehouse_id) REFERENCES warehouse(org_id,id);
-- Older scanners used the same business key before warehouse scope was stored separately.
UPDATE alert a SET scope_warehouse_id=coalesce(t.destination_warehouse_id,w.id),last_scan_id=a.id
FROM warehouse w LEFT JOIN transfer_line t ON (t.org_id,t.transit_warehouse_id)=(w.org_id,w.id)
WHERE a.org_id=w.org_id AND a.kind='expiry' AND split_part(a.dedup_key,':',1)='expiry'
    AND split_part(a.dedup_key,':',2)=w.id::text AND split_part(a.dedup_key,':',3)=a.subject_id::text;
CREATE INDEX alert_warehouse_list ON alert(org_id,scope_warehouse_id,id DESC);
CREATE INDEX alert_in_app_pending ON alert_delivery(created_at,org_id,alert_id)
    WHERE channel='in_app' AND status='pending';
CREATE INDEX alert_in_app_inbox ON alert_delivery(org_id,target_ref,alert_id DESC)
    WHERE channel='in_app' AND status='sent';
CREATE FUNCTION schedule_expiry_scan() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_schedule(org_id,job_name,next_run_at) VALUES(NEW.id,'expiry_scan',now());
    RETURN NEW;
END $$;
CREATE TRIGGER organization_expiry_scan AFTER INSERT ON organization
    FOR EACH ROW EXECUTE FUNCTION schedule_expiry_scan();
INSERT INTO job_schedule(org_id,job_name,next_run_at)
SELECT id,'expiry_scan',now() FROM organization ON CONFLICT DO NOTHING;
