mod finance;
mod identity;
mod inventory;
mod orders;
mod payments;

use super::*;

struct Validation<'a> {
    call: &'a Call,
    data: &'a Value,
    window: Option<&'a Window>,
    org: Uuid,
    intent: Option<Intent>,
    analysis: Option<&'a analysis::Analysis>,
    snapshot: Option<Uuid>,
    warehouses: &'a [Uuid],
    payload: &'a Value,
    complete_last_page: bool,
    cutoff: Option<&'a EvidenceCutoff>,
}

#[derive(Default)]
struct CollectedEvidence {
    id: Uuid,
    facts: Vec<Fact>,
    missing: Vec<String>,
    window: Option<Window>,
    warehouse_scope: Option<WarehouseScope>,
    warehouse_labels: Vec<WarehouseLabel>,
    target: Option<Target>,
}

impl CollectedEvidence {
    fn add(&mut self, label: String, value: &Value, unit: Option<&str>, cost: bool) {
        if let Some(value) = scalar(value) {
            self.facts.push(Fact {
                label,
                value,
                unit: unit.map(str::to_owned),
                evidence_id: self.id,
                dependencies: vec![],
                cost,
            });
        }
    }
}

pub(crate) const INVENTORY_COST_GAP: &str = "库存成本和报损金额在当前权限下不可见。";

pub fn check_result(
    call: &Call,
    data: &Value,
    window: Option<&Window>,
    org: Uuid,
    intent: Option<Intent>,
) -> Result<(Evidence, Vec<Fact>, Vec<String>), Error> {
    check_planned_result(call, data, window, org, intent, None)
}

pub(crate) fn check_planned_result(
    call: &Call,
    data: &Value,
    window: Option<&Window>,
    org: Uuid,
    intent: Option<Intent>,
    analysis: Option<&analysis::Analysis>,
) -> Result<(Evidence, Vec<Fact>, Vec<String>), Error> {
    let read_at = timestamp(&data["read_at"]).ok_or(Error::Unavailable)?;
    if data["source"] != call.tool.source()
        || !matches!(data["coverage"].as_str(), Some("complete" | "partial"))
    {
        return Err(Error::Unavailable);
    }
    let snapshot = if matches!(
        call.tool,
        Tool::InventoryPeriodSummary | Tool::InventoryLossRanking
    ) {
        Some(
            data["evidence_ref"]
                .as_str()
                .and_then(|v| Uuid::parse_str(v).ok())
                .ok_or(Error::Unavailable)?,
        )
    } else {
        None
    };
    let warehouses: Vec<Uuid> = serde_json::from_value(
        data.get("warehouse_ids")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map_err(|_| Error::Unavailable)?;
    let mut out = CollectedEvidence {
        id: Uuid::now_v7(),
        ..Default::default()
    };
    if data["coverage"] == "partial" {
        out.missing
            .push("来源只覆盖部分已授权的记录或统计区间。".into());
    }
    let payload = if data.get("data").is_some() {
        &data["data"]
    } else {
        data
    };
    let complete_last_page = data["coverage"] == "complete" && payload["next_cursor"].is_null();
    let cutoff = timestamp(&call.args["as_of"]).map(|end_exclusive| EvidenceCutoff {
        end_exclusive,
        timezone: window
            .map(|w| w.timezone)
            .unwrap_or(chrono_tz::Asia::Shanghai),
    });
    if let Some(cutoff) = &cutoff {
        if call.tool == Tool::OrderFulfillment {
            if timestamp(&data["as_of"]) != Some(cutoff.end_exclusive) {
                return Err(Error::Unavailable);
            }
        } else if timestamp(&payload["cutoff"]) != Some(cutoff.end_exclusive)
            || payload["mode"] != "historical"
            || payload["snapshot_id"]
                .as_str()
                .and_then(|v| Uuid::parse_str(v).ok())
                .is_none()
        {
            return Err(Error::Unavailable);
        }
    }
    let check = Validation {
        call,
        data,
        window,
        org,
        intent,
        analysis,
        snapshot,
        warehouses: &warehouses,
        payload,
        complete_last_page,
        cutoff: cutoff.as_ref(),
    };
    match call.tool {
        Tool::InventoryPeriodSummary => inventory::period_summary(&check, &mut out)?,
        Tool::InventoryLossRanking => inventory::loss_ranking(&check, &mut out)?,
        Tool::OrderFulfillment => orders::fulfillment(&check, &mut out)?,
        Tool::FinanceOpenItems if call.args.get("aggregate").is_some() => {
            finance::open_items_aggregate(&check, &mut out)?
        }
        Tool::FinanceOpenItems | Tool::FinanceAllocationTrace | Tool::FinanceDifferences => {
            finance::open_items_and_differences(&check, &mut out)?
        }
        Tool::FinanceSettlementEvidence => finance::settlement(&check, &mut out)?,
        Tool::FinanceInstructionStatus => finance::instruction(&check, &mut out)?,
        Tool::AccountSelfStatus | Tool::AccountSubjectStatus => {
            identity::account_status(&check, &mut out)?
        }
        Tool::PsiSelfOrganization | Tool::FinanceSelfOrganization => {
            identity::organization_roles(&check, &mut out)?
        }
        Tool::PsiMemberScope | Tool::FinanceMemberScope => {
            identity::member_scope(&check, &mut out)?
        }
        Tool::LotTrace => inventory::lot_trace(&check, &mut out)?,
        Tool::PaymentOperationStatus => payments::operation_status(&check, &mut out)?,
        Tool::PaymentRefundSummary => payments::refund_summary(&check, &mut out)?,
        Tool::PaymentStatementDifferences => payments::statement_differences(&check, &mut out)?,
        Tool::InventoryEvidencePage
        | Tool::InventoryCatalogueMatch
        | Tool::PurchaseOrderCandidates => return Err(Error::Invalid),
    }
    if out.facts.is_empty()
        && out.missing.is_empty()
        && !(call.tool == Tool::OrderFulfillment && cutoff.is_some())
    {
        out.missing.push("来源未返回可核实的事实。".into());
    }
    let consistency = snapshot
        .is_none()
        .then(|| observation_digest(call.tool, data, &out.facts, false));
    let evidence = Evidence {
        id: out.id,
        call: call.clone(),
        read_at,
        source_watermark: scalar(&data["source_watermark"])
            .or_else(|| scalar(&payload["source_watermark"]))
            .or_else(|| {
                cutoff
                    .as_ref()
                    .and_then(|_| scalar(&payload["snapshot_id"]))
            }),
        snapshot,
        window: out.window,
        cutoff,
        period_role: None,
        warehouses,
        warehouse_scope: out.warehouse_scope,
        warehouse_labels: out.warehouse_labels,
        target: out.target,
        consistency,
        has_more_finance_rows: call
            .tool
            .has_finance_pages()
            .then(|| payload["next_cursor"].is_string()),
    };
    Ok((evidence, out.facts, out.missing))
}
