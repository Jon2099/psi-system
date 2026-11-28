GRANT USAGE ON SCHEMA public,psi_archive TO __ROLE__;
GRANT EXECUTE ON FUNCTION public.prune_command_receipts() TO __ROLE__;

GRANT SELECT ON organization,member,member_role,warehouse,warehouse_grant,sku,lot,stock_control,
    stock_balance,stock_doc,stock_doc_line,stock_entry,reservation,sales_order,sales_order_line,
    transfer_line,transfer_leg,reversal_source,reversal_request,trade_posting,trade_line,outbox,
    consumer_inbox,consumer_inbox_progress,outbox_dead_letter,job_schedule,report_dirty,
    inventory_daily_balance,report_snapshot,report_snapshot_row,alert,alert_delivery,
    member_directory_ref,rejected_trade_correction,trade_scan_snapshot,trade_receipt_check,
    trade_receipt_discrepancy,current_psi_rejection,psi_archive.outbox,psi_archive.consumer_inbox,
    psi_archive.outbox_dead_letter TO __ROLE__;

GRANT INSERT ON alert,alert_delivery,audit_event,consumer_inbox,consumer_inbox_progress,inbox_conflict,
    inventory_daily_balance,outbox_dead_letter,reservation_event,stock_control,trade_receipt_check,
    trade_receipt_discrepancy,psi_archive.alert,psi_archive.consumer_inbox,psi_archive.outbox,
    psi_archive.outbox_dead_letter TO __ROLE__;
GRANT UPDATE ON alert,alert_delivery,consumer_inbox_progress,inventory_daily_balance,job_schedule,
    trade_receipt_check TO __ROLE__;
GRANT UPDATE (attempts,lease_id,lease_until,next_attempt_at,delivered_at,dead_at,first_failed_at,payload,archive_ref,archived_at)
    ON outbox TO __ROLE__;
GRANT UPDATE (status,attempts,lease_id,lease_until,next_attempt_at,processed_at,applied_at,dead_at,dead_reason,last_error,
    payload,archive_ref,archived_at) ON consumer_inbox TO __ROLE__;
GRANT UPDATE (error_detail,attempts,first_failed_at,last_failed_at,status,replayed_at,replayed_by)
    ON outbox_dead_letter TO __ROLE__;
GRANT UPDATE (finance_status,finance_reply_event_id,finance_reply_version,finance_error) ON trade_posting TO __ROLE__;
GRANT UPDATE (finance_entry_id) ON trade_line TO __ROLE__;
GRANT UPDATE (state,hold_id,last_error,acquire_unresolved,lease_id,lease_until,next_attempt_at)
    ON reversal_request TO __ROLE__;
GRANT UPDATE (attempt_id,next_check_at,checked_at,source_watermark,proof_status)
    ON rejected_trade_correction TO __ROLE__;
GRANT UPDATE (released,state,released_at,released_reason,version) ON reservation TO __ROLE__;
GRANT UPDATE (reserved) ON stock_balance TO __ROLE__;
GRANT UPDATE (version) ON sales_order TO __ROLE__;
GRANT UPDATE (enabled,archived_at) ON warehouse TO __ROLE__;
GRANT UPDATE (id) ON lot,sales_order_line,report_snapshot,trade_scan_snapshot TO __ROLE__;
GRANT UPDATE (org_id) ON stock_control TO __ROLE__;
GRANT UPDATE (dispatch_line_id) ON transfer_line TO __ROLE__;
GRANT UPDATE (token_hash) ON member_directory_ref TO __ROLE__;
GRANT DELETE ON alert,alert_delivery,member_directory_ref,outbox_dead_letter,report_dirty,
    report_snapshot,report_snapshot_row,trade_scan_snapshot TO __ROLE__;

GRANT SELECT ON trace_export,member_capability,lot_business_warehouse,recall_shipment_progress,
    effective_sales_return,recall_lot,recall_case,recall_exposure,recall_contact,recall_disposition,
    return_source,receipt_source,purchase_order_line,opening_import_row TO __ROLE__;
GRANT SELECT (org_id,id,contact_ref) ON partner TO __ROLE__;
GRANT SELECT (org_id,doc_id) ON posting TO __ROLE__;
GRANT UPDATE (status,attempts,retry_at,lease_id,lease_until,snapshot_at,generated_at,row_count,
    byte_count,sha256,object_etag,contact_cases,error_code,object_deleted_at) ON trace_export TO __ROLE__;
