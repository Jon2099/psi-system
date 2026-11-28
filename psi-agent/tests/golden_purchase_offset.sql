-- Load into the isolated PSI database after golden_inventory.sql.
-- psql variables: org_id, warehouse_id (use the second visible warehouse), sku_id.
\set ON_ERROR_STOP on
begin;
set local lock_timeout = '5s';
lock table purchase_order in share row exclusive mode;

create temporary table golden_offset on commit drop as
select :'org_id'::uuid as org, :'warehouse_id'::uuid as warehouse, :'sku_id'::uuid as sku,
       gen_random_uuid() as supplier, gen_random_uuid() as purchase_id, gen_random_uuid() as purchase_line,
       gen_random_uuid() as receipt_doc, gen_random_uuid() as receipt_line, gen_random_uuid() as receipt_posting,
       gen_random_uuid() as return_doc, gen_random_uuid() as return_line, gen_random_uuid() as return_posting;

do $fixture$
declare
    fixture golden_offset%rowtype;
    actor uuid;
    lot uuid := gen_random_uuid();
    bucket uuid := gen_random_uuid();
    activity record;
    event_id uuid;
    payload jsonb;
    envelope jsonb;
    receipt_at constant timestamptz := '2026-11-24 12:00:00+08';
    returned_at constant timestamptz := '2026-11-25 12:00:00+08';
    due constant date := date '2026-11-30';
begin
    select * into strict fixture from golden_offset;
    if not exists (select from organization where id = fixture.org and name = '经营评测夹具')
        or not exists (select from warehouse where (org_id, id) = (fixture.org, fixture.warehouse) and code = 'GOLD-B')
        or not exists (select from sku where (org_id, id) = (fixture.org, fixture.sku) and code = 'GOLD-EACH')
        or exists (select from purchase_order where org_id = fixture.org and doc_no = 'GOLD-OFFSET') then
        raise exception 'Load the return-offset fixture once into the isolated golden inventory database';
    end if;
    select m.id into strict actor from member m
    join member_role r on (r.org_id, r.member_id) = (m.org_id, m.id)
    join warehouse_grant g on (g.org_id, g.member_id) = (m.org_id, m.id)
    where m.org_id = fixture.org and g.warehouse_id = fixture.warehouse and r.role_code = 'warehouse_supervisor';

    insert into partner (org_id, id, code, name, is_supplier)
    values (fixture.org, fixture.supplier, 'GOLD-OFFSET-SUPPLIER', '评测退货供应商', true);
    insert into purchase_order (org_id, id, doc_no, partner_id, partner_name, business_date, due_on, status, created_by)
    values (fixture.org, fixture.purchase_id, 'GOLD-OFFSET', fixture.supplier, '评测退货供应商',
        date '2026-11-24', due, 'confirmed', actor);
    insert into purchase_order_line (org_id, id, order_id, line_no, warehouse_id, sku_id, sku_description, unit_code,
        unit_qty, base_per_unit, ordered, net_price_per_base, net_minor, received)
    values (fixture.org, fixture.purchase_line, fixture.purchase_id, 1, fixture.warehouse, fixture.sku, '评测退货商品',
        '件', 1, 1, 1, 72, 7200, 1);
    insert into lot (org_id, id, sku_id, internal_no, label_snapshot, first_received_at)
    values (fixture.org, lot, fixture.sku, 'GOLD-OFFSET-LOT', '{}', receipt_at);
    insert into stock_control (org_id, warehouse_id, sku_id)
    values (fixture.org, fixture.warehouse, fixture.sku);
    insert into stock_balance (org_id, id, warehouse_id, sku_id, lot_id, quality)
    values (fixture.org, bucket, fixture.warehouse, fixture.sku, lot, 'qualified');

    for activity in
        select * from (values
            ('receipt', fixture.receipt_doc, fixture.receipt_line, fixture.receipt_posting, receipt_at, 1, null::uuid),
            ('purchase_return', fixture.return_doc, fixture.return_line, fixture.return_posting, returned_at, -1, fixture.receipt_line)
        ) as movements (kind, doc, line, posting, booked_at, sign, original)
        order by booked_at
    loop
        event_id := gen_random_uuid();
        insert into stock_doc (org_id, id, doc_no, kind, status, business_date, created_by, partner_id)
        values (fixture.org, activity.doc, 'GOLD-OFFSET-' || activity.kind, activity.kind,
            'draft', (activity.booked_at at time zone 'Asia/Shanghai')::date, actor, fixture.supplier);
        insert into stock_doc_line (org_id, id, doc_id, line_no, warehouse_id, sku_id, lot_id, base_qty,
            unit_code, unit_qty, base_per_unit, sku_description, target_quality, quality_reason)
        values (fixture.org, activity.line, activity.doc, 1, fixture.warehouse, fixture.sku, lot, 1,
            '件', 1, 1, '评测退货商品', 'qualified', 'golden-offset');
        if activity.kind = 'receipt' then
            insert into receipt_source (org_id, doc_line_id, purchase_line_id, warehouse_id, sku_id, lot_id)
            values (fixture.org, activity.line, fixture.purchase_line, fixture.warehouse, fixture.sku, lot);
        else
            insert into return_source (org_id, doc_line_id, original_line_id, warehouse_id, sku_id, lot_id, bucket_id)
            values (fixture.org, activity.line, activity.original, fixture.warehouse, fixture.sku, lot, bucket);
        end if;
        insert into posting (org_id, id, doc_id, posted_at, posted_by)
        values (fixture.org, activity.posting, activity.doc, activity.booked_at, actor);
        insert into trade_posting (org_id, posting_id, doc_id, partner_id, trade_type, currency, due_on,
            current_event_id, finance_status, finance_reply_event_id, finance_reply_version)
        values (fixture.org, activity.posting, activity.doc, fixture.supplier, activity.kind,
            'CNY', due, event_id, 'booked', gen_random_uuid(), 1);
        insert into trade_line (org_id, doc_line_id, posting_id, doc_id, purchase_line_id, original_line_id,
            base_qty, net_price_per_base, amount_minor, cost_minor)
        values (fixture.org, activity.line, activity.posting, activity.doc, fixture.purchase_line,
            activity.original, 1, 72, 7200, 7200);
        insert into stock_entry (org_id, id, posting_id, doc_id, doc_line_id, leg_no, bucket_id, warehouse_id,
            quality, sku_id, lot_id, delta_qty, delta_value, posted_at)
        values (fixture.org, gen_random_uuid(), activity.posting, activity.doc, activity.line, 1, bucket,
            fixture.warehouse, 'qualified', fixture.sku, lot, activity.sign, 7200 * activity.sign, activity.booked_at);
        payload := jsonb_build_object('posting_id', activity.posting, 'doc_id', activity.doc, 'trade_type', activity.kind,
            'entry_type', activity.kind, 'partner_id', fixture.supplier, 'currency', 'CNY', 'due_on', due,
            'lines', jsonb_build_array(jsonb_strip_nulls(jsonb_build_object('line_id', activity.line,
                'order_line_id', fixture.purchase_line, 'original_line_id', activity.original,
                'amount_minor', '7200', 'cost_minor', '7200'))));
        envelope := jsonb_build_object('event_id', event_id, 'type', 'TradePosted.v1', 'org_id', fixture.org,
            'aggregate_id', activity.posting, 'aggregate_version', 1, 'correlation_id', 'GOLD-OFFSET',
            'occurred_at', to_char(activity.booked_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"'), 'payload', payload);
        insert into outbox (org_id, event_id, destination, event_type, aggregate_id, aggregate_version,
            occurred_at, correlation_id, payload, envelope_hash, delivered_at)
        values (fixture.org, event_id, 'finance', 'TradePosted.v1', activity.posting, 1,
            activity.booked_at, 'GOLD-OFFSET', payload, sha256(convert_to(envelope::text, 'UTF8')), activity.booked_at);
        update stock_doc set status = 'posted', version = version + 1 where (org_id, id) = (fixture.org, activity.doc);
        update posting set sealed_at = posted_at where (org_id, id) = (fixture.org, activity.posting);
    end loop;
end
$fixture$;

select jsonb_build_object('org_id', org, 'offset_order_id', purchase_id, 'order_line_id', purchase_line,
    'partner_id', supplier, 'receipt_doc', receipt_doc, 'receipt_line', receipt_line, 'receipt_posting', receipt_posting,
    'return_doc', return_doc, 'return_line', return_line, 'return_posting', return_posting)
from golden_offset;
commit;
