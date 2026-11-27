SELECT NOT EXISTS (
        SELECT FROM count_scope s WHERE s.org_id=$1 AND s.count_doc_id=$2 AND (s.state<>'frozen'
        OR (s.empty_checked_at IS NULL AND NOT EXISTS(
            SELECT FROM count_result r WHERE (r.org_id,r.scope_id)=(s.org_id,s.id))))
    ) AND NOT EXISTS (SELECT FROM count_scope s JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
        JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id)
        WHERE s.org_id=$1 AND s.count_doc_id=$2 AND (r.actual_qty IS NULL OR r.book_qty<>b.on_hand)) AS complete,
    EXISTS(SELECT FROM count_scope s JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
        WHERE s.org_id=$1 AND s.count_doc_id=$2 AND r.actual_qty<>r.book_qty) AS difference,
    EXISTS(SELECT FROM count_scope s JOIN count_result r ON (r.org_id,r.scope_id)=(s.org_id,s.id)
        JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id)
        WHERE s.org_id=$1 AND s.count_doc_id=$2 AND r.actual_qty<b.reserved) AS reserved
