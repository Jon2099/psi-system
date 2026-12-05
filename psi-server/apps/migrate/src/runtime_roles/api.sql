GRANT USAGE ON SCHEMA public,psi_archive TO __ROLE__;
GRANT SELECT ON organization,member,member_role,member_capability,warehouse,warehouse_grant,business_warehouse_grant,
    partner,sku,sku_unit,purchase_order,purchase_order_line,sales_order,sales_order_line,lot,
    stock_control,stock_balance,stock_doc,stock_doc_line,stock_doc_approval_history,posting,stock_entry,
    reservation,reservation_event,receipt_source,shipment_source,return_source,reversal_source,
    reversal_request,receipt_exception,unidentified_return,inspection,inspection_disposition,
    recall_case,recall_lot,recall_contact,recall_disposition,recall_exposure,recall_review,
    transfer_line,transfer_leg,count_scope,count_result,trade_posting,trade_line,command_result,
    outbox,consumer_inbox,consumer_inbox_progress,inbox_conflict,opening_import,opening_import_row,
    inventory_daily_balance,report_dirty,report_snapshot,report_snapshot_row,alert,alert_delivery,
    member_directory_ref,rejected_trade_correction,trade_scan_snapshot,trade_scan_row,
    recall_case_shipment,recall_shipment_progress,recall_shipment_check,effective_sales_return,
    current_psi_rejection,loss_line_scope,reversal_original_scope,lot_business_warehouse,
    psi_archive.outbox,psi_archive.consumer_inbox TO __ROLE__;

GRANT INSERT ON audit_event,command_result,consumer_inbox,count_result,count_scope,inbox_conflict,
    inspection,inspection_disposition,lot,member,member_directory_ref,member_role,opening_import,organization,
    opening_import_row,outbox,partner,posting,purchase_order,purchase_order_line,recall_case,
    recall_contact,recall_disposition,recall_exposure,recall_lot,recall_review,receipt_source,
    rejected_trade_correction,report_dirty,report_snapshot,report_snapshot_row,reservation,
    reservation_event,return_source,reversal_request,reversal_source,sales_order,sales_order_line,
    shipment_source,sku,sku_unit,stock_balance,stock_control,stock_doc,stock_doc_approval_history,
    stock_doc_line,stock_entry,trade_line,trade_posting,trade_scan_row,trade_scan_snapshot,
    transfer_leg,transfer_line,unidentified_return,warehouse,warehouse_grant TO __ROLE__;

GRANT UPDATE ON command_result,count_result,count_scope,inspection,lot,member,opening_import,
    opening_import_row,posting,purchase_order,purchase_order_line,recall_case,recall_contact,
    recall_lot,recall_review,rejected_trade_correction,report_dirty,reservation,return_source,
    reversal_request,reversal_source,sales_order,sales_order_line,sku,stock_balance,stock_doc,
    stock_doc_line,trade_posting,transfer_line,unidentified_return,warehouse TO __ROLE__;
GRANT UPDATE (status,version,acked_by,acked_at,resolved_by,resolved_at,resolution) ON alert TO __ROLE__;
GRANT DELETE ON alert_delivery,member_role,sku_unit,stock_doc_line,trade_scan_snapshot,warehouse_grant TO __ROLE__;
GRANT UPDATE (org_id) ON member_role,member_capability,warehouse_grant,sku_unit,stock_control TO __ROLE__;
GRANT UPDATE (id) ON organization,partner,trade_scan_snapshot TO __ROLE__;
GRANT UPDATE (code,name,enabled,contact_ref,is_supplier,is_customer,is_producer,min_delivery_days,catalog_version)
    ON partner TO __ROLE__;
GRANT UPDATE (measure_mode,base_per_unit) ON sku_unit TO __ROLE__;
GRANT UPDATE (doc_line_id) ON receipt_source,shipment_source TO __ROLE__;
-- The count separation check uses participation metadata without reading evidence or reasons.
GRANT SELECT (org_id,resource_id,actor_ref,action) ON audit_event TO __ROLE__;

GRANT SELECT ON trace_export TO __ROLE__;
GRANT INSERT (org_id,id,member_id,lot_id,warehouse_ids,include_cost,include_contacts,requested_at,expires_at)
    ON trace_export TO __ROLE__;
