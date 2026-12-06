use super::*;

pub(super) fn period_summary(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        window,
        intent,
        analysis,
        snapshot,
        warehouses,
        ..
    } = *check;
    let window = window.ok_or(Error::Unavailable)?;
    let scope = WarehouseScope::from_receipt(data).ok_or(Error::Unavailable)?;
    let cost = data["cost_visible"].as_bool().ok_or(Error::Unavailable)?;
    let grouped = call.args["group_by"] == "warehouse";
    if !inventory_matches(data, window, snapshot.unwrap(), warehouses)
        || data["scope"]["group_by"] != call.args["group_by"]
        || call
            .args
            .get("warehouse_ids")
            .is_some_and(|ids| !same_ids(ids, &data["warehouse_ids"]))
        || call
            .args
            .get("sku_ids")
            .is_some_and(|ids| !same_ids(ids, &data["scope"]["sku_ids"]))
        || (call.args.get("warehouse_ids").is_some() && scope == WarehouseScope::Enterprise)
        || (cost && data["currency"] != "CNY")
    {
        return Err(Error::Unavailable);
    }
    out.window = Some(window.clone());
    out.warehouse_scope = Some(scope);
    if let Ok(labels) =
        serde_json::from_value::<Vec<WarehouseLabel>>(data["scope"]["warehouse_labels"].clone())
        && labels.len() == warehouses.len()
        && labels.iter().map(|label| label.id).collect::<BTreeSet<_>>()
            == warehouses.iter().copied().collect()
        && labels
            .iter()
            .all(|label| !label.name.trim().is_empty() && !label.name.chars().any(char::is_control))
    {
        out.warehouse_labels = labels;
    }
    if !cost {
        out.missing.push(INVENTORY_COST_GAP.into());
    }
    if data["coverage"] == "complete"
        && timestamp(&data["covered_until"]).is_some_and(|t| t >= window.end_exclusive)
    {
        let list = data["rows"].as_array().ok_or(Error::Unavailable)?;
        let mut observed = BTreeSet::new();
        let mut labels = Vec::with_capacity(list.len());
        for row in list {
            let sku = row["sku_id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or(Error::Unavailable)?;
            let (warehouse, label) = if grouped && row["in_transit"] == true {
                if data["scope"]["include_transit"] != true || !row["warehouse_id"].is_null() {
                    return Err(Error::Unavailable);
                }
                (None, Some("在途库存".into()))
            } else if grouped {
                let warehouse = row["warehouse_id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .filter(|id| warehouses.contains(id))
                    .ok_or(Error::Unavailable)?;
                let name = scalar(&row["warehouse_name"])
                    .filter(|_| row["warehouse_name"].is_string())
                    .ok_or(Error::Unavailable)?;
                let code = scalar(&row["warehouse_code"])
                    .filter(|_| row["warehouse_code"].is_string())
                    .ok_or(Error::Unavailable)?;
                (Some(warehouse), Some(format!("{name}（{code}）")))
            } else {
                (None, None)
            };
            if !observed.insert((warehouse, sku)) {
                return Err(Error::Unavailable);
            }
            labels.push(label);
        }
        if let Some(ids) = call.args.get("sku_ids") {
            let expected: BTreeSet<Uuid> =
                serde_json::from_value(ids.clone()).map_err(|_| Error::Unavailable)?;
            let examined = observed
                .iter()
                .filter(|(warehouse, _)| !grouped || warehouse.is_some())
                .count();
            let groups = if grouped { warehouses.len() } else { 1 };
            if examined != groups * expected.len()
                || observed.iter().any(|(_, sku)| !expected.contains(sku))
            {
                return Err(Error::Unavailable);
            }
        }
        if let Some(analysis) = analysis {
            if cost {
                for (label, value, unit) in analysis::inventory_facts(analysis, list, &labels)? {
                    out.add(label, &value, unit, true);
                }
            }
        } else {
            if list.is_empty() {
                out.add("可列出的商品分项".into(), &json!("0"), Some("项"), false);
            }
            for (row, label) in list.iter().zip(labels).take(100) {
                if row["missing"]
                    .as_array()
                    .is_some_and(|values| !values.is_empty())
                {
                    continue;
                }
                let name = scalar(&row["sku_name"])
                    .or_else(|| scalar(&row["sku_id"]))
                    .ok_or(Error::Unavailable)?;
                let item = match specification(&row["sku_specification"]) {
                    Some(value) => format!("{name} · {value}"),
                    None => name,
                };
                let item = match label {
                    Some(label) => format!("{label} · {item}"),
                    None => item,
                };
                let unit = scalar(&row["base_unit"])
                    .filter(|_| row["base_unit"].is_string())
                    .ok_or(Error::Unavailable)?;
                let loss = intent != Some(Intent::Inventory);
                let inventory = intent != Some(Intent::Loss);
                if inventory {
                    out.add(
                        format!("{item} · 期末库存"),
                        &inventory_quantity(&row["closing_qty"])?,
                        Some(&unit),
                        false,
                    );
                }
                if loss {
                    out.add(
                        format!("{item} · 期间净报损"),
                        &inventory_quantity(&row["loss_qty"])?,
                        Some(&unit),
                        false,
                    );
                }
                if cost {
                    if inventory {
                        out.add(
                            format!("{item} · 期末库存成本"),
                            &inventory_amount(&row["closing_value_minor"])?,
                            Some("元"),
                            true,
                        );
                    }
                    if loss {
                        out.add(
                            format!("{item} · 期间净报损成本"),
                            &inventory_amount(&row["loss_value_minor"])?,
                            Some("元"),
                            true,
                        );
                    }
                }
            }
            if list.len() > 100 {
                out.missing
                    .push("仅展示前 100 个分项，请缩小查询范围查看其余结果。".into());
            }
        }
    } else {
        out.missing
            .push("数据水位不足以核实整个期间的库存与报损。".into());
    }
    Ok(())
}

pub(super) fn loss_ranking(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        window,
        snapshot,
        warehouses,
        ..
    } = *check;
    let window = window.ok_or(Error::Unavailable)?;
    if !inventory_matches(data, window, snapshot.unwrap(), warehouses)
        || data["evidence_ref"] != call.args["evidence_ref"]
        || data["rank_by"] != call.args["rank_by"]
    {
        return Err(Error::Unavailable);
    }
    out.window = Some(window.clone());
    out.warehouse_scope = Some(WarehouseScope::from_receipt(data).ok_or(Error::Unavailable)?);
    let by_cost = call.args["rank_by"] == "cost";
    if by_cost && (data["cost_visible"] != true || data["currency"] != "CNY") {
        return Err(Error::Forbidden);
    }
    if data["coverage"] == "complete"
        && timestamp(&data["covered_until"]).is_some_and(|t| t >= window.end_exclusive)
    {
        let list = data["rows"].as_array().ok_or(Error::Unavailable)?;
        if list.is_empty() {
            let basis = if by_cost { "金额" } else { "数量" };
            out.add(
                format!("可排序的报损批次（按{basis}）"),
                &json!("0"),
                Some("批"),
                by_cost,
            );
        }
        for row in list {
            let label = scalar(&row["lot_no"]).ok_or(Error::Unavailable)?;
            let rank = row["rank"]
                .as_u64()
                .filter(|rank| *rank > 0 && *rank <= call.args["limit"].as_u64().unwrap_or(5))
                .ok_or(Error::Unavailable)?;
            let unit = scalar(&row["base_unit"])
                .filter(|_| row["base_unit"].is_string())
                .ok_or(Error::Unavailable)?;
            if by_cost {
                out.add(
                    format!("{label} · 报损金额第 {rank} 名"),
                    &inventory_amount(&row["loss_value_minor"])?,
                    Some("元"),
                    true,
                );
            } else {
                out.add(
                    format!("{label} · {unit}组报损数量第 {rank} 名"),
                    &inventory_quantity(&row["loss_qty"])?,
                    Some(&unit),
                    false,
                );
            }
        }
    } else if data["coverage"] == "complete" {
        out.missing
            .push("数据水位不足以核实整个期间的批次净报损排行。".into());
    }
    Ok(())
}

pub(super) fn lot_trace(check: &Validation<'_>, out: &mut CollectedEvidence) -> Result<(), Error> {
    let Validation {
        call,
        data,
        payload,
        complete_last_page,
        ..
    } = *check;
    if data["lot"]["lot_id"] != call.args["lot_id"]
        || call
            .args
            .get("warehouse_ids")
            .is_some_and(|ids| !same_ids(ids, &data["warehouse_ids"]))
    {
        return Err(Error::Unavailable);
    }
    let list = payload["items"].as_array().ok_or(Error::Unavailable)?;
    if call.args["recall_only"] == true {
        if payload["trace_kind"] != "recall" {
            return Err(Error::Unavailable);
        }
        out.facts = recall_reason_facts(list, out.id, &mut out.missing)?;
        if !payload["next_cursor"].is_null() {
            out.missing.push("仅展示首批召回记录。".into());
        }
    } else {
        let unit = data["lot"]["base_unit"].as_str();
        for row in list {
            out.add(
                "追溯记录 · 类型".into(),
                &json!(trace_record_label(row)),
                None,
                false,
            );
            let reference = row
                .get("doc_no")
                .or_else(|| row.get("case_no"))
                .unwrap_or(&Value::Null);
            out.add("追溯记录 · 来源编号".into(), reference, None, false);
            if let Ok(quantity) = inventory_quantity(&row["delta_qty"]) {
                out.add("追溯记录 · 数量变化".into(), &quantity, unit, false);
            }
        }
        if list.is_empty() && complete_last_page {
            let label = if call.args["cursor"].is_string() {
                "本页可见追溯记录"
            } else {
                "可见追溯记录"
            };
            out.add(label.into(), &json!("未找到"), None, false);
        }
        if !payload["next_cursor"].is_null() {
            out.missing.push("仅展示首批追溯记录。".into());
        }
    }
    Ok(())
}
