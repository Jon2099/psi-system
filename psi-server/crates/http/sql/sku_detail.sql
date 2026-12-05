SELECT jsonb_build_object(
    'id', s.id, 'code', s.code, 'name', s.name, 'enabled', s.enabled,
    'specification', s.specification, 'base_unit', s.base_unit, 'qty_scale', s.qty_scale,
    'tracking_mode', s.tracking_mode, 'inspection_required', s.inspection_required,
    'expiry_required', s.expiry_required, 'shelf_life_rule', s.shelf_life_rule,
    'rule_version', s.rule_version, 'catalog_version', s.catalog_version, 'min_receipt_days', s.min_receipt_days,
    'min_ship_days', s.min_ship_days, 'warning_days', s.warning_days,
    'storage_requirements', s.storage_requirements,
    'units', (SELECT jsonb_agg(jsonb_build_object(
        'unit_code', u.unit_code, 'measure_mode', u.measure_mode, 'base_per_unit', u.base_per_unit::text
    ) ORDER BY u.unit_code) FROM sku_unit u WHERE (u.org_id, u.sku_id) = (s.org_id, s.id))
)
FROM sku s
WHERE s.org_id = $1 AND s.id = $2
