use super::{self as business, Call, Evidence, Fact, Intent, Plan, Tool};
use crate::{error::Error, policy::Review};
use serde_json::{Value, json};
use uuid::Uuid;

pub type ToolReceipt = (Value, (Evidence, Vec<Fact>, Vec<String>));

pub struct Results<'a> {
    plan: &'a Plan,
    purchase_query: bool,
    verify_channel: bool,
    warehouse_scope_unavailable: bool,
    facts: Vec<Fact>,
    evidence: Vec<Evidence>,
    missing: Vec<String>,
    purchase_observations: Vec<(Evidence, Value)>,
}

impl<'a> Results<'a> {
    pub fn new(plan: &'a Plan, verify_channel: bool) -> Self {
        let purchase_query = plan.intent == Some(Intent::Funds)
            && plan
                .calls
                .iter()
                .any(|call| call.tool == Tool::OrderFulfillment);
        Self {
            plan,
            purchase_query,
            verify_channel: purchase_query && verify_channel,
            warehouse_scope_unavailable: false,
            facts: vec![],
            evidence: vec![],
            missing: plan.missing.clone(),
            purchase_observations: vec![],
        }
    }

    pub fn observe(
        &mut self,
        batch: Vec<(Call, Result<ToolReceipt, Error>)>,
        review: impl Fn() -> Result<Review, Error>,
    ) -> Result<Option<Vec<Call>>, Error> {
        self.warehouse_scope_unavailable = batch.iter().any(|(call, result)| {
            call.tool == Tool::InventoryPeriodSummary
                && matches!(result, Err(Error::WarehouseScopeUnavailable))
        });
        if self.warehouse_scope_unavailable {
            return Ok(None);
        }
        let mut followups = Vec::new();
        for (call, result) in batch {
            match result {
                Ok((receipt, (item, mut facts, mut gaps))) => {
                    let content = review()?;
                    if call.tool == Tool::InventoryPeriodSummary
                        && let Some(rank_by) = &self.plan.rank_by
                    {
                        if rank_by == "quantity" {
                            gaps.retain(|gap| gap != business::INVENTORY_COST_GAP);
                        }
                        if receipt["coverage"] == "complete" {
                            let rank = Call {
                                tool: Tool::InventoryLossRanking,
                                args: json!({"evidence_ref":item.snapshot,"rank_by":rank_by,"limit":5}),
                            };
                            self.add_followup(&content, &mut followups, rank)?;
                        }
                        self.missing.append(&mut gaps);
                        continue;
                    }
                    for next in linked_calls(&call, &receipt, self.plan.intent, self.verify_channel)
                    {
                        self.add_followup(&content, &mut followups, next)?;
                    }
                    if self.purchase_query && !content.masked_value(&receipt)? {
                        self.purchase_observations.push((item.clone(), receipt));
                    }
                    if self.purchase_query && call.tool == Tool::FinanceInstructionStatus {
                        gaps.retain(|gap| gap != business::FINANCE_INSTRUCTION_CHANNEL_GAP);
                    }
                    if let Some(role) = item.period_role {
                        for gap in &mut gaps {
                            *gap = format!("{} · {gap}", role.label());
                        }
                    }
                    self.evidence.push(item);
                    self.facts.append(&mut facts);
                    self.missing.append(&mut gaps);
                }
                Err(error) => {
                    let gap = business::source_gap(call.tool, &error);
                    self.missing.push(match self.plan.period(&call).1 {
                        Some(role) => format!("{} · {gap}", role.label()),
                        None => gap,
                    });
                }
            }
        }
        Ok(Some(followups))
    }

    fn add_followup(
        &mut self,
        content: &Review,
        followups: &mut Vec<Call>,
        call: Call,
    ) -> Result<(), Error> {
        if content.masked(&call.args)? {
            self.missing.push("部分内容按当前策略隐藏。".into());
        } else {
            followups.push(call);
        }
        Ok(())
    }

    pub fn warehouse_scope_unavailable(&self) -> bool {
        self.warehouse_scope_unavailable
    }

    pub fn exhausted(&mut self) {
        self.missing
            .push("本轮证据校验达到工具预算，请缩小查询范围。".into());
    }

    pub fn finish(mut self) -> (Vec<Fact>, Vec<Evidence>, Vec<String>) {
        let mut summary_position = 0;
        if self.purchase_query {
            if let Some(conclusions) = crate::purchase::conclusion(&self.purchase_observations) {
                summary_position = 1;
                self.facts.splice(0..0, conclusions.facts);
                self.missing.extend(conclusions.gap.map(str::to_owned));
            } else {
                self.missing
                    .push("核对整张采购单的实付、退货抵扣和有效核销后才能确认结清。".into());
            }
        }
        if self
            .plan
            .calls
            .iter()
            .any(|call| call.tool == Tool::AccountSelfStatus)
            && self
                .plan
                .calls
                .iter()
                .any(|call| call.tool == Tool::OrderFulfillment)
        {
            for tool in [Tool::AccountSelfStatus, Tool::OrderFulfillment] {
                let Some(position) = self.facts.iter().position(|fact| {
                    self.evidence
                        .iter()
                        .any(|source| source.id == fact.evidence_id && source.call.tool == tool)
                }) else {
                    continue;
                };
                if position >= summary_position {
                    let fact = self.facts.remove(position);
                    self.facts.insert(summary_position, fact);
                    summary_position += 1;
                }
            }
        }
        (self.facts, self.evidence, self.missing)
    }
}

fn linked_calls(
    call: &Call,
    receipt: &Value,
    intent: Option<Intent>,
    verify_channel: bool,
) -> Vec<Call> {
    let payload = receipt.get("data").unwrap_or(receipt);
    let mut next = Vec::new();
    let collection = |field| {
        payload
            .get(field)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let uuid = |value: &Value| value.as_str().and_then(|id| Uuid::parse_str(id).ok());
    match call.tool {
        Tool::PsiMemberScope | Tool::FinanceMemberScope => {
            if let Some(reference) = payload["target_ref"].as_str() {
                next.push(Call {
                    tool: Tool::AccountSubjectStatus,
                    args: json!({"target_ref":reference}),
                });
            }
        }
        Tool::OrderFulfillment if intent == Some(Intent::Funds) => {
            let Some(partner) = uuid(&receipt["partner_id"]) else {
                return next;
            };
            if receipt["currency"] != "CNY" {
                return next;
            }
            for posting in collection("rows")
                .iter()
                .filter_map(|line| line["postings"].as_array())
                .flatten()
            {
                if matches!(
                    posting["kind"].as_str(),
                    Some("receipt" | "purchase_return")
                ) && (call.args.get("as_of").is_some() || posting["finance_status"] == "booked")
                    && let Some(id) = uuid(&posting["posting_id"])
                {
                    let mut args = json!({"posting_id":id,"partner_id":partner,"currency":"CNY","book":"supplier","limit":25});
                    if let Some(cutoff) = call.args.get("as_of") {
                        args["as_of"] = cutoff.clone();
                    }
                    next.push(Call {
                        tool: Tool::FinanceOpenItems,
                        args,
                    });
                }
            }
        }
        Tool::FinanceOpenItems if intent == Some(Intent::Funds) => {
            for row in collection("items") {
                if ((row["entry_type"] == "receipt" && row["direction"] == "credit")
                    || (row["entry_type"] == "purchase_return" && row["direction"] == "debit"))
                    && let Some(id) = uuid(&row["item_id"])
                {
                    let mut args = json!({"item_id":id,"limit":25});
                    if let Some(cutoff) = call.args.get("as_of") {
                        args["as_of"] = cutoff.clone();
                    }
                    next.push(Call {
                        tool: Tool::FinanceAllocationTrace,
                        args,
                    });
                }
            }
            if let Some(cursor) = payload["next_cursor"].as_str() {
                let mut page = call.clone();
                page.args["cursor"] = json!(cursor);
                next.push(page);
            }
        }
        Tool::FinanceAllocationTrace => {
            for row in collection("items") {
                for side in [&row["debit"], &row["credit"]] {
                    if side["kind"] == "settlement"
                        && let Some(id) = uuid(&side["id"])
                    {
                        let mut args = json!({"settlement_id":id});
                        if let Some(cutoff) = call.args.get("as_of") {
                            args["as_of"] = cutoff.clone();
                        }
                        next.push(Call {
                            tool: Tool::FinanceSettlementEvidence,
                            args,
                        });
                    }
                }
            }
            if intent == Some(Intent::Funds)
                && let Some(cursor) = payload["next_cursor"].as_str()
            {
                let mut page = call.clone();
                page.args["cursor"] = json!(cursor);
                next.push(page);
            }
        }
        Tool::FinanceSettlementEvidence
            if verify_channel
                && call.args.get("as_of").is_none()
                && receipt["coverage"] == "complete"
                && payload["source"] == "payment"
                && payload["simulated"] == false
                && payload["status"] == "posted"
                && payload["book"] == "supplier"
                && payload["direction"] == "out"
                && payload["currency"] == "CNY" =>
        {
            if let Some(id) = uuid(&payload["instruction_id"]) {
                for tool in [Tool::FinanceInstructionStatus, Tool::PaymentOperationStatus] {
                    next.push(Call {
                        tool,
                        args: json!({"instruction_id":id}),
                    });
                }
            }
        }
        _ => {}
    }
    next
}
