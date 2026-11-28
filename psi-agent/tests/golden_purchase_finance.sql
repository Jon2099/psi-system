-- Load into an isolated standard finance database. Use the JSON from golden_purchase_offset.sql as link.
-- psql variables: link, issuer, subject.
\set ON_ERROR_STOP on
begin;
set local lock_timeout = '5s';
lock table finance_member in share row exclusive mode;
create temporary table golden_finance_actor on commit drop as
select :'link'::jsonb as link, :'issuer'::text as issuer, :'subject'::text as subject;

do $fixture$
declare
    input golden_finance_actor%rowtype;
    org uuid;
    supplier uuid;
    member_id uuid := gen_random_uuid();
    payable uuid := gen_random_uuid();
    credit uuid := gen_random_uuid();
begin
    if exists (select from finance_member) or exists (select from clearing_item)
        or not exists (select from finance_installation where mode = 'standard') then
        raise exception 'Load the return-offset fixture into an empty standard finance database';
    end if;
    select * into strict input from golden_finance_actor;
    org := (input.link ->> 'org_id')::uuid;
    supplier := (input.link ->> 'partner_id')::uuid;
    insert into finance_member (org_id, id, issuer, subject)
    values (org, member_id, input.issuer, input.subject);
    insert into finance_role (org_id, member_id, role) values (org, member_id, 'allocator');
    insert into clearing_item (org_id, id, kind, partner_id, book, side, currency, amount_minor, applied_minor, booked_at)
    values (org, payable, 'trade', supplier, 'supplier', 'credit', 'CNY', 7200, 7200, '2026-11-24 12:00:00+08'),
           (org, credit, 'trade', supplier, 'supplier', 'debit', 'CNY', 7200, 7200, '2026-11-25 12:00:00+08');
    insert into open_item (org_id, id, source_system, posting_id, doc_id, line_id, order_line_id,
        entry_type, original_item_id, due_on, cost_minor)
    values (org, payable, 'psi', (input.link ->> 'receipt_posting')::uuid,
        (input.link ->> 'receipt_doc')::uuid, (input.link ->> 'receipt_line')::uuid,
        (input.link ->> 'order_line_id')::uuid, 'receipt', null, date '2026-11-30', 7200),
           (org, credit, 'psi', (input.link ->> 'return_posting')::uuid,
        (input.link ->> 'return_doc')::uuid, (input.link ->> 'return_line')::uuid,
        (input.link ->> 'order_line_id')::uuid, 'purchase_return', payable, date '2026-11-30', 7200);
    insert into allocation (org_id, id, debit_item_id, credit_item_id, debit_kind, credit_kind, partner_id, book,
        currency, amount_minor, operator_member_id, booked_at)
    values (org, gen_random_uuid(), credit, payable, 'trade', 'trade', supplier, 'supplier',
        'CNY', 7200, member_id, '2026-11-25 12:05:00+08');
end
$fixture$;
commit;
