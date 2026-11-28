WITH items AS (
    SELECT i.partner_id,i.book,i.currency,i.side AS direction,o.due_on,
        i.amount_minor AS original,i.applied_minor AS applied
    FROM clearing_item i JOIN open_item o USING(org_id,id)
    WHERE $2::uuid IS NULL AND i.org_id=$1
        AND ($3::uuid IS NULL OR i.partner_id=$3) AND ($4::text IS NULL OR i.book=$4)
        AND ($5::text IS NULL OR i.currency=$5) AND ($6::text IS NULL OR i.side=$6)
        AND i.amount_minor>i.applied_minor
    UNION ALL
    SELECT r.partner_id,r.book,r.currency,r.direction,r.due_on,r.original_minor,r.applied_minor
    FROM finance_snapshot s
    LEFT JOIN finance_history_cutoff c USING (org_id,cutoff,snapshot_id)
    CROSS JOIN LATERAL (
        SELECT data FROM jsonb_array_elements(s.items) AS captured(data)
        WHERE c.snapshot_id IS NULL
        UNION ALL
        SELECT data FROM finance_history_open_rows(c.org_id,c.stream_id,c.timeline,c.cutoff,c.through_lsn)
        WHERE c.snapshot_id IS NOT NULL
    ) historical
    CROSS JOIN LATERAL jsonb_to_record(historical.data) AS r(
        partner_id uuid,book text,currency text,direction text,due_on date,original_minor bigint,applied_minor bigint)
    WHERE s.org_id=$1 AND s.snapshot_id=$2 AND ($3 IS NULL OR r.partner_id=$3)
        AND ($4 IS NULL OR r.book=$4) AND ($5 IS NULL OR r.currency=$5)
        AND ($6 IS NULL OR r.direction=$6) AND r.original_minor>r.applied_minor
), groups AS (
    SELECT partner_id,book,currency,direction,due_on,count(*) AS item_count,sum(original) AS original,sum(applied) AS applied
    FROM items GROUP BY partner_id,book,currency,direction,due_on
), keyed AS (
    SELECT g.*,concat_ws('/',book,partner_id,currency,coalesce(to_char(due_on,'YYYY-MM-DD'),'undated'),direction) COLLATE "C" AS key
    FROM groups g
)
SELECT key,jsonb_build_object('partner_id',partner_id,'book',book,'currency',currency,'direction',direction,'due_on',due_on,
    'overdue_days',CASE WHEN due_on IS NOT NULL THEN greatest($7::date-due_on,0) END,
    'due_status',CASE WHEN due_on IS NULL THEN 'undated' WHEN due_on<$7 THEN 'overdue' WHEN due_on=$7 THEN 'due_today' ELSE 'not_due' END,
    'original_minor',original::text,'applied_minor',applied::text,'unapplied_minor',(original-applied)::text,'item_count',item_count)
FROM keyed WHERE $8::text IS NULL OR key>$8 ORDER BY key LIMIT $9
