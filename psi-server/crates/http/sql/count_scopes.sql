SELECT jsonb_strip_nulls(jsonb_build_object('scope_id',s.id,'warehouse_id',s.warehouse_id,'sku_id',s.sku_id,'state',s.state,
    'version',s.version,'frozen_by',s.frozen_by,'frozen_at',s.frozen_at,'empty_checked_by',s.empty_checked_by,
    'empty_checked_at',s.empty_checked_at,'released_by',s.released_by,'released_at',s.released_at,'released_reason',s.released_reason))
FROM count_scope s JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(s.org_id,s.warehouse_id) AND g.member_id=$2
WHERE s.org_id=$1 AND s.count_doc_id=$3 ORDER BY s.warehouse_id,s.sku_id
