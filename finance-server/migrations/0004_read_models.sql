CREATE VIEW finance_open_read AS
SELECT o.org_id,o.id,jsonb_build_object(
    'item_id',o.id,'posting_id',o.posting_id,'doc_id',o.doc_id,'line_id',o.line_id,
    'order_line_id',o.order_line_id,'source_system',o.source_system,'entry_type',o.entry_type,
    'due_on',o.due_on,'original_item_id',o.original_item_id,'partner_id',i.partner_id,
    'book',i.book,'direction',i.side,'currency',i.currency,'original_minor',i.amount_minor::text,
    'applied_minor',i.applied_minor::text,'unapplied_minor',(i.amount_minor-i.applied_minor)::text,
    'held_minor',i.held_minor::text,'available_minor',(i.amount_minor-i.applied_minor-i.held_minor)::text,
    'version',i.version,'booked_at',i.booked_at) AS data
FROM open_item o JOIN clearing_item i USING(org_id,id);

CREATE VIEW finance_settlement_read AS
SELECT s.org_id,s.id,jsonb_build_object(
    'settlement_id',s.id,'item_id',s.id,'source',s.source,'status',s.status,'partner_id',i.partner_id,
    'book',i.book,'direction',s.direction,'currency',i.currency,'amount_minor',i.amount_minor::text,
    'applied_minor',i.applied_minor::text,'available_minor',CASE WHEN s.status='posted' AND s.reversal_of IS NULL
        THEN (i.amount_minor-i.applied_minor-i.held_minor)::text ELSE '0' END,
    'version',i.version,'booked_at',i.booked_at,'instruction_id',s.instruction_id,
    'bank_business_date',s.bank_business_date,'reviewed_by',s.reviewed_by,'reversal_of',s.reversal_of,
    'registered_by',s.registered_by,'simulated',s.simulated,'in_transit',
    coalesce(s.bank_business_date < (i.booked_at AT TIME ZONE 'Asia/Shanghai')::date,false),
    'bank_reference',s.bank_reference,'evidence_ref',s.evidence_ref) AS data
FROM settlement s JOIN clearing_item i USING(org_id,id);

CREATE VIEW finance_allocation_read AS
SELECT a.org_id,a.id,jsonb_build_object(
    'allocation_id',a.id,'debit_item_id',a.debit_item_id,'credit_item_id',a.credit_item_id,
    'amount_minor',a.amount_minor::text,'currency',a.currency,'book',a.book,'partner_id',a.partner_id,
    'direction',CASE WHEN a.reverses_allocation_id IS NULL THEN 'forward' ELSE 'reverse' END,
    'reverses_allocation_id',a.reverses_allocation_id,'booked_at',a.booked_at,'reason',a.reason,
    'debit',jsonb_build_object('kind',CASE WHEN a.debit_kind='trade' THEN 'open_item' ELSE 'settlement' END,'id',a.debit_item_id),
    'credit',jsonb_build_object('kind',CASE WHEN a.credit_kind='trade' THEN 'open_item' ELSE 'settlement' END,'id',a.credit_item_id)
) AS data FROM allocation a;

CREATE VIEW finance_instruction_read AS
SELECT f.org_id,f.id,jsonb_build_object(
    'instruction_id',f.id,'kind',f.kind,'status',f.status,'currency',f.currency,'amount_minor',f.amount_minor::text,
    'partner_id',f.partner_id,'merchant_id',f.merchant_id,'requested_by',f.requested_by,'approved_by',f.approved_by,
    'retry_root_id',f.retry_root_id,'retry_of',f.retry_of,'version',f.version,'failure_code',f.failure_code,
    'review_reason',f.review_reason,'original_payment_id',f.original_payment_id,'refund_reason',f.refund_reason,
    'payee_snapshot',f.payee_snapshot-'account_no_token','payee_account_id',f.payee_account_id,'payee_version',f.payee_version,
    'settlement_id',s.id,'operation_id',f.operation_id,'updated_at',f.updated_at) AS data
FROM fund_instruction f LEFT JOIN settlement s ON s.org_id=f.org_id AND s.instruction_id=f.id;

CREATE VIEW finance_difference_read AS
SELECT d.org_id,d.id,(to_jsonb(d)-'org_id'-'id') || jsonb_build_object(
    'difference_id',id,'expected_minor',expected_minor::text,'actual_minor',actual_minor::text,
    'difference_minor',(actual_minor::numeric-expected_minor::numeric)::text) AS data
FROM reconciliation_difference d;

CREATE VIEW finance_member_read AS
SELECT m.org_id,m.id,jsonb_build_object('org_id',m.org_id,'member_id',m.id,'issuer',m.issuer,'subject',m.subject,
    'enabled',m.enabled,'version',m.version,'roles',ARRAY(SELECT r.role FROM finance_role r
        WHERE r.org_id=m.org_id AND r.member_id=m.id ORDER BY r.role)) AS data FROM finance_member m;

CREATE VIEW finance_bank_read AS
SELECT b.org_id,b.id,(to_jsonb(b)-'org_id'-'id'-'account_no_token') || jsonb_build_object('bank_account_id',b.id) AS data
FROM bank_account b;

CREATE VIEW finance_payee_read AS
SELECT p.org_id,p.id,(to_jsonb(p)-'org_id'-'id'-'snapshot') ||
    (p.snapshot-'account_no_token') || jsonb_build_object('payee_account_id',p.id,
    'has_duplicate_token',EXISTS(SELECT 1 FROM payee_account other WHERE other.org_id=p.org_id AND other.id<>p.id
      AND other.snapshot->>'account_no_token'=p.snapshot->>'account_no_token' AND other.status<>'disabled')) AS data
FROM payee_account p;

CREATE TABLE finance_merchant_read (
    org_id uuid NOT NULL,
    member_id uuid NOT NULL,
    merchant_id uuid NOT NULL,
    PRIMARY KEY (org_id,member_id,merchant_id),
    FOREIGN KEY (org_id,member_id) REFERENCES finance_member
);
