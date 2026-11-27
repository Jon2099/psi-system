ALTER TABLE sales_order ADD COLUMN confirmed_at timestamptz;
WITH evidence AS (
    SELECT org_id,resource_id,occurred_at AS confirmed_at FROM audit_event
    WHERE action='sales.confirm' AND resource_type='sales_order' AND result='succeeded'
    UNION ALL
    SELECT org_id,resource_id,created_at FROM command_result
    WHERE command_type='sales.confirm' AND response_status=200
), first_confirmation AS (
    SELECT org_id,resource_id,min(confirmed_at) AS confirmed_at FROM evidence GROUP BY org_id,resource_id
)
UPDATE sales_order o SET confirmed_at=c.confirmed_at FROM first_confirmation c
WHERE (o.org_id,o.id)=(c.org_id,c.resource_id);
CREATE INDEX sales_order_confirmation ON sales_order(org_id,confirmed_at,id) WHERE confirmed_at IS NOT NULL;
CREATE INDEX sales_report_owner ON command_result(org_id,actor_ref,resource_id) WHERE command_type='report.sales';
CREATE INDEX trade_by_sales_line ON trade_line(org_id,sales_line_id) WHERE sales_line_id IS NOT NULL;
