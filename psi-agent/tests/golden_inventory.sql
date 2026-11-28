-- Load into an empty PSI business database after applying its migrations.
-- psql variables: org_id, issuer, and subject for the authorized fixture account.
\set ON_ERROR_STOP on
begin;
set local lock_timeout = '5s';
lock table organization in share row exclusive mode;

create temporary table golden_inventory_actor on commit drop as
select :'org_id'::uuid as org_id, :'issuer'::text as issuer, :'subject'::text as subject,
       gen_random_uuid() as member_id, gen_random_uuid() as reviewer_id,
       gen_random_uuid() as warehouse_id, gen_random_uuid() as other_warehouse_id,
       gen_random_uuid() as hidden_warehouse_id, gen_random_uuid() as sku_id,
       gen_random_uuid() as weighed_sku_id;

do $fixture$
declare
    actor golden_inventory_actor%rowtype;
    sku_lot uuid := gen_random_uuid();
    weighed_lot uuid := gen_random_uuid();
    sku_bucket uuid := gen_random_uuid();
    weighed_bucket uuid := gen_random_uuid();
    line record;
    batch_id uuid;
    row_id uuid;
    doc_id uuid;
    line_id uuid;
    post_id uuid;
    supplier_id uuid := gen_random_uuid();
    order_id uuid := gen_random_uuid();
    order_line_id uuid := gen_random_uuid();
    event_id uuid := gen_random_uuid();
    event_payload jsonb;
    event_envelope jsonb;
    opening_at constant timestamptz := '2026-11-09 12:00:00+08';
    receipt_at constant timestamptz := '2026-11-16 12:00:00+08';
    loss_at constant timestamptz := '2026-11-19 12:00:00+08';
begin
    if exists (select from organization) then
        raise exception 'Load the golden inventory fixture into an empty PSI business database';
    end if;
    select * into strict actor from golden_inventory_actor;
    insert into organization (id, name) values (actor.org_id, '经营评测夹具');
    insert into member (org_id, id, issuer, subject, cost_access)
    values (actor.org_id, actor.member_id, actor.issuer, actor.subject, true),
           (actor.org_id, actor.reviewer_id, 'https://golden-fixture.invalid', actor.reviewer_id::text, false);
    insert into member_role (org_id, member_id, role_code)
    values (actor.org_id, actor.member_id, 'warehouse_supervisor');
    insert into warehouse (org_id, id, code, name, timezone, kind)
    values (actor.org_id, actor.warehouse_id, 'GOLD-A', '中心仓', 'Asia/Shanghai', 'saleable'),
           (actor.org_id, actor.other_warehouse_id, 'GOLD-B', '中心仓', 'Asia/Shanghai', 'saleable'),
           (actor.org_id, actor.hidden_warehouse_id, 'GOLD-H', '隔离仓', 'Asia/Shanghai', 'saleable');
    insert into warehouse_grant (org_id, member_id, warehouse_id)
    values (actor.org_id, actor.member_id, actor.warehouse_id),
           (actor.org_id, actor.member_id, actor.other_warehouse_id);

    insert into sku (org_id, id, code, name, specification, base_unit, qty_scale, tracking_mode,
        expiry_required, shelf_life_rule, rule_version, min_receipt_days, min_ship_days, warning_days)
    values (actor.org_id, actor.sku_id, 'GOLD-EACH', '评测商品', '标准装', '件', 0, 'lot', false, '{}', 1, 0, 0, 0),
           (actor.org_id, actor.weighed_sku_id, 'GOLD-KG', '评测称重商品', '散装', 'kg', 2, 'lot', false, '{}', 1, 0, 0, 0);
    insert into sku_unit (org_id, sku_id, unit_code, measure_mode, base_per_unit)
    select org_id, id, base_unit, 'fixed', 1 from sku where org_id = actor.org_id;
    insert into lot (org_id, id, sku_id, internal_no, label_snapshot, first_received_at)
    values (actor.org_id, sku_lot, actor.sku_id, 'GOLD-LOT-A', '{}', '2026-11-09 12:00:00+08'),
           (actor.org_id, weighed_lot, actor.weighed_sku_id, 'GOLD-LOT-KG', '{}', opening_at);
    insert into stock_control (org_id, warehouse_id, sku_id)
    values (actor.org_id, actor.warehouse_id, actor.sku_id),
           (actor.org_id, actor.warehouse_id, actor.weighed_sku_id);
    insert into stock_balance (org_id, id, warehouse_id, sku_id, lot_id, quality, on_hand, value)
    values (actor.org_id, sku_bucket, actor.warehouse_id, actor.sku_id, sku_lot, 'qualified', 14, 16800),
           (actor.org_id, weighed_bucket, actor.warehouse_id, actor.weighed_sku_id, weighed_lot, 'qualified', 1.75, 1750);

    batch_id := gen_random_uuid();
    doc_id := gen_random_uuid();
    post_id := gen_random_uuid();
    insert into opening_import (org_id, id, kind, status, source_ref, source_hash, total_rows,
        total_minor, requested_by, business_date)
    values (actor.org_id, batch_id, 'stock', 'draft', 'GOLD-OPEN',
        sha256(convert_to('GOLD-OPEN', 'UTF8')), 2, 11750, actor.member_id, date '2026-11-09');
    insert into stock_doc (org_id, id, doc_no, kind, status, business_date, created_by, approved_by)
    values (actor.org_id, doc_id, 'GOLD-OPEN', 'opening', 'approved',
        date '2026-11-09', actor.member_id, actor.reviewer_id);
    insert into posting (org_id, id, doc_id, posted_at, posted_by)
    values (actor.org_id, post_id, doc_id, opening_at, actor.reviewer_id);
    for line in
        select * from (values
            (1, actor.sku_id, sku_lot, sku_bucket, '件', 10::numeric, 10000),
            (2, actor.weighed_sku_id, weighed_lot, weighed_bucket, 'kg', 1.75::numeric, 1750)
        ) as rows (number, sku, lot, bucket, unit, quantity, amount)
    loop
        row_id := gen_random_uuid();
        line_id := gen_random_uuid();
        insert into opening_import_row (org_id, id, import_id, row_no, payload, status)
        values (actor.org_id, row_id, batch_id, line.number,
            jsonb_build_object('base_qty', line.quantity, 'value_minor', line.amount), 'pending');
        insert into stock_doc_line (org_id, id, doc_id, line_no, warehouse_id, sku_id, lot_id, base_qty,
            unit_code, unit_qty, base_per_unit, sku_description, opening_import_id, opening_row_id,
            opening_import_key, input_value_minor, target_quality, quality_reason)
        values (actor.org_id, line_id, doc_id, line.number, actor.warehouse_id, line.sku, line.lot, line.quantity,
            line.unit, line.quantity, 1, '期初评测夹具', batch_id, row_id,
            format('%s:%s', batch_id, line.number), line.amount, 'qualified', 'opening');
        insert into stock_entry (org_id, id, posting_id, doc_id, doc_line_id, leg_no, bucket_id,
            warehouse_id, quality, sku_id, lot_id, delta_qty, delta_value, posted_at)
        values (actor.org_id, gen_random_uuid(), post_id, doc_id, line_id, 1, line.bucket, actor.warehouse_id,
            'qualified', line.sku, line.lot, line.quantity, line.amount, opening_at);
    end loop;
    update opening_import set status = 'validating' where org_id = actor.org_id and id = batch_id;
    update opening_import_row set status = 'valid', version = version + 1, validated_facts = payload
    where org_id = actor.org_id and import_id = batch_id;
    update opening_import set status = 'approved', approved_by = actor.reviewer_id,
        approved_at = opening_at where org_id = actor.org_id and id = batch_id;
    update opening_import_row set status = 'posted', version = version + 1
    where org_id = actor.org_id and import_id = batch_id;
    update stock_doc set status = 'posted', version = version + 1 where org_id = actor.org_id and id = doc_id;
    update posting set sealed_at = posted_at where org_id = actor.org_id and id = post_id;
    update opening_import set status = 'posted', posted_at = opening_at, stock_doc_id = doc_id,
        posting_id = post_id where org_id = actor.org_id and id = batch_id;

    doc_id := gen_random_uuid();
    line_id := gen_random_uuid();
    post_id := gen_random_uuid();
    insert into partner (org_id, id, code, name, is_supplier)
    values (actor.org_id, supplier_id, 'GOLD-SUPPLIER', '评测供应商', true);
    insert into purchase_order (org_id, id, doc_no, partner_id, partner_name, business_date, due_on, status, created_by)
    values (actor.org_id, order_id, 'GOLD-PO', supplier_id, '评测供应商',
        date '2026-11-16', date '2026-11-30', 'confirmed', actor.member_id);
    insert into purchase_order_line (org_id, id, order_id, line_no, warehouse_id, sku_id, sku_description, unit_code,
        unit_qty, base_per_unit, ordered, net_price_per_base, net_minor, received)
    values (actor.org_id, order_line_id, order_id, 1, actor.warehouse_id, actor.sku_id, '期内入库夹具',
        '件', 6, 1, 6, 15.33333333, 9200, 6);
    insert into stock_doc (org_id, id, doc_no, kind, status, business_date, created_by, partner_id)
    values (actor.org_id, doc_id, 'GOLD-RECEIPT', 'receipt', 'draft', date '2026-11-16', actor.member_id, supplier_id);
    insert into stock_doc_line (org_id, id, doc_id, line_no, warehouse_id, sku_id, lot_id, base_qty,
        unit_code, unit_qty, base_per_unit, sku_description, target_quality, quality_reason)
    values (actor.org_id, line_id, doc_id, 1, actor.warehouse_id, actor.sku_id, sku_lot, 6,
        '件', 6, 1, '期内入库夹具', 'qualified', 'receipt');
    insert into receipt_source (org_id, doc_line_id, purchase_line_id, warehouse_id, sku_id, lot_id)
    values (actor.org_id, line_id, order_line_id, actor.warehouse_id, actor.sku_id, sku_lot);
    insert into posting (org_id, id, doc_id, posted_at, posted_by)
    values (actor.org_id, post_id, doc_id, receipt_at, actor.member_id);
    insert into trade_posting (org_id, posting_id, doc_id, partner_id, trade_type, currency, due_on, current_event_id)
    values (actor.org_id, post_id, doc_id, supplier_id, 'receipt', 'CNY', date '2026-11-30', event_id);
    insert into trade_line (org_id, doc_line_id, posting_id, doc_id, purchase_line_id, base_qty,
        net_price_per_base, amount_minor, cost_minor)
    values (actor.org_id, line_id, post_id, doc_id, order_line_id, 6, 15.33333333, 9200, 9200);
    insert into stock_entry (org_id, id, posting_id, doc_id, doc_line_id, leg_no, bucket_id,
        warehouse_id, quality, sku_id, lot_id, delta_qty, delta_value, posted_at)
    values (actor.org_id, gen_random_uuid(), post_id, doc_id, line_id, 1, sku_bucket, actor.warehouse_id,
        'qualified', actor.sku_id, sku_lot, 6, 9200, receipt_at);
    event_payload := jsonb_build_object('posting_id', post_id, 'doc_id', doc_id, 'trade_type', 'receipt',
        'entry_type', 'receipt', 'partner_id', supplier_id, 'currency', 'CNY', 'due_on', '2026-11-30',
        'lines', jsonb_build_array(jsonb_build_object('line_id', line_id, 'order_line_id', order_line_id,
            'amount_minor', '9200', 'cost_minor', '9200')));
    event_envelope := jsonb_build_object('event_id', event_id, 'type', 'TradePosted.v1', 'org_id', actor.org_id,
        'aggregate_id', post_id, 'aggregate_version', 1,
        'occurred_at', to_char(receipt_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'),
        'correlation_id', 'GOLD-RECEIPT', 'payload', event_payload);
    insert into outbox (org_id, event_id, destination, event_type, aggregate_id, aggregate_version, occurred_at,
        correlation_id, payload, envelope_hash)
    values (actor.org_id, event_id, 'finance', 'TradePosted.v1', post_id, 1, receipt_at,
        'GOLD-RECEIPT', event_payload, sha256(convert_to(event_envelope::text, 'UTF8')));
    update stock_doc set status = 'posted', version = version + 1 where org_id = actor.org_id and id = doc_id;
    update posting set sealed_at = posted_at where org_id = actor.org_id and id = post_id;

    doc_id := gen_random_uuid();
    line_id := gen_random_uuid();
    post_id := gen_random_uuid();
    insert into stock_doc (org_id, id, doc_no, kind, status, business_date, created_by, last_edited_by)
    values (actor.org_id, doc_id, 'GOLD-LOSS-1', 'loss', 'draft', date '2026-11-19', actor.member_id, actor.member_id);
    insert into stock_doc_line (org_id, id, doc_id, line_no, warehouse_id, sku_id, lot_id, base_qty,
        unit_code, unit_qty, base_per_unit, sku_description, loss_bucket_id, responsible_member_id,
        loss_reason_code, reason, evidence_ref)
    values (actor.org_id, line_id, doc_id, 1, actor.warehouse_id, actor.sku_id, sku_lot, 2,
        '件', 2, 1, '报损评测夹具', sku_bucket, actor.member_id, 'damaged', '合成破损', 'golden-loss');
    update stock_doc set status = 'submitted', version = 2 where org_id = actor.org_id and id = doc_id;
    update stock_doc set status = 'approved', version = 3, approved_by = actor.reviewer_id
    where org_id = actor.org_id and id = doc_id;
    insert into stock_doc_approval_history (org_id, id, doc_id, doc_version, action, from_status,
        to_status, actor_id, occurred_at, reviewed_content)
    values (actor.org_id, gen_random_uuid(), doc_id, 3, 'approve', 'submitted', 'approved',
        actor.reviewer_id, loss_at, loss_review_content(actor.org_id, doc_id));
    insert into posting (org_id, id, doc_id, posted_at, posted_by)
    values (actor.org_id, post_id, doc_id, loss_at, actor.reviewer_id);
    insert into stock_entry (org_id, id, posting_id, doc_id, doc_line_id, leg_no, bucket_id,
        warehouse_id, quality, sku_id, lot_id, delta_qty, delta_value, posted_at)
    values (actor.org_id, gen_random_uuid(), post_id, doc_id, line_id, 1, sku_bucket, actor.warehouse_id,
        'qualified', actor.sku_id, sku_lot, -2, -2400, loss_at);
    update stock_doc set status = 'posted', version = 4 where org_id = actor.org_id and id = doc_id;
    update posting set sealed_at = posted_at where org_id = actor.org_id and id = post_id;
end
$fixture$;

select jsonb_build_object('org_id', org_id, 'warehouse_id', warehouse_id, 'other_warehouse_id', other_warehouse_id,
    'hidden_warehouse_id', hidden_warehouse_id, 'sku_id', sku_id, 'weighed_sku_id', weighed_sku_id,
    'timezone', 'Asia/Shanghai', 'period_start', '2026-11-16T00:00:00+08:00', 'period_end', '2026-11-23T00:00:00+08:00')
from golden_inventory_actor;
commit;
