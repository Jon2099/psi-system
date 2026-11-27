CREATE FUNCTION schedule_inventory_daily() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_schedule(org_id,job_name,next_run_at) VALUES(NEW.id,'inventory_daily_balance',now())
        ON CONFLICT DO NOTHING;
    RETURN NEW;
END $$;
CREATE TRIGGER organization_inventory_daily AFTER INSERT ON organization FOR EACH ROW EXECUTE FUNCTION schedule_inventory_daily();
INSERT INTO job_schedule(org_id,job_name,next_run_at)
    SELECT id,'inventory_daily_balance',now() FROM organization ON CONFLICT DO NOTHING;
CREATE INDEX daily_bucket_date ON inventory_daily_balance(org_id,warehouse_id,sku_id,lot_id,quality,business_date DESC);
