-- PostgreSQL row locks require UPDATE on at least one column. These identity
-- columns provide a lock privilege without allowing their values to change.
DO $$
DECLARE relation text; key_column text;
BEGIN
    FOR relation,key_column IN VALUES
        ('organization','id'),('member_role','org_id'),('member_capability','org_id'),('warehouse_grant','org_id'),
        ('sku_unit','org_id'),('partner','id'),('stock_control','org_id'),
        ('receipt_source','doc_line_id'),('shipment_source','doc_line_id'),
        ('lot','id'),('sales_order_line','id'),('transfer_line','dispatch_line_id'),
        ('member_directory_ref','token_hash'),('report_snapshot','id'),('trade_scan_snapshot','id')
    LOOP
        EXECUTE format('CREATE TRIGGER runtime_lock_key_immutable BEFORE UPDATE OF %I ON public.%I
            FOR EACH ROW WHEN (OLD.%I IS DISTINCT FROM NEW.%I)
            EXECUTE FUNCTION public.psi_reject_history_change()',key_column,relation,key_column,key_column);
    END LOOP;
END
$$;
