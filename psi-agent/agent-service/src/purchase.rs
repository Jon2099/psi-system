use crate::business::{Evidence, Fact, Tool, format_yuan, timestamp};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

fn id(value: &Value) -> Option<Uuid> {
    value.as_str()?.parse().ok()
}

fn integer(value: &Value) -> Option<i128> {
    value.as_str()?.parse().ok()
}

fn has_quantity(value: &Value) -> Option<bool> {
    quantity(value).map(|value| value != 0)
}

fn quantity(value: &Value) -> Option<i128> {
    let text = value.as_str()?;
    let (whole, fractional) = text
        .split_once('.')
        .map_or((text, None), |(whole, fractional)| {
            (whole, Some(fractional))
        });
    if whole.is_empty()
        || !whole.bytes().all(|c| c.is_ascii_digit())
        || fractional.is_some_and(|digits| {
            digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|c| c.is_ascii_digit())
        })
    {
        return None;
    }
    let partial = if let Some(digits) = fractional {
        digits
            .parse::<i128>()
            .ok()?
            .checked_mul(10_i128.pow(6 - digits.len() as u32))?
    } else {
        0
    };
    whole
        .parse::<i128>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(partial)
}

fn payload(value: &Value) -> &Value {
    value.get("data").unwrap_or(value)
}

type Observations<'a> = &'a [(Evidence, Value)];

#[derive(Clone, Copy)]
struct LedgerCutoff {
    at: Option<DateTime<Utc>>,
    snapshot: Option<Uuid>,
}

impl LedgerCutoff {
    fn verify(&mut self, value: &Value) -> Option<()> {
        if let Some(at) = self.at {
            if timestamp(&value["cutoff"]) != Some(at) || value["mode"] != "historical" {
                return None;
            }
            let snapshot = id(&value["snapshot_id"])?;
            if self
                .snapshot
                .replace(snapshot)
                .is_some_and(|old| old != snapshot)
            {
                return None;
            }
        }
        Some(())
    }
}

fn finance_rows<'a>(
    observations: Observations<'a>,
    tool: Tool,
    key: &str,
    wanted: Uuid,
    dependencies: &mut BTreeSet<Uuid>,
    cutoff: &mut LedgerCutoff,
) -> Option<Vec<&'a Value>> {
    let mut rows = Vec::new();
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    loop {
        let (source, result) = observations.iter().find(|(source, _)| {
            source.call.tool == tool
                && id(&source.call.args[key]) == Some(wanted)
                && source.call.args["cursor"].as_str() == cursor
        })?;
        if result["coverage"] != "complete" {
            return None;
        }
        dependencies.insert(source.id);
        let data = payload(result);
        cutoff.verify(data)?;
        rows.extend(data["items"].as_array()?);
        match &data["next_cursor"] {
            Value::Null => return Some(rows),
            Value::String(next) if !next.is_empty() && seen.insert(next.as_str()) => {
                cursor = Some(next)
            }
            _ => return None,
        }
    }
}

struct TradeLine {
    order_line: Uuid,
    kind: String,
    original: Option<Uuid>,
    quantity: Option<i128>,
}

struct Payable {
    source_line: Uuid,
    original_minor: i128,
    applied_minor: i128,
    remaining_minor: i128,
}

struct ReturnCredit {
    source_line: Uuid,
    original_item: Uuid,
    available_minor: i128,
    remaining_minor: i128,
}

struct PaymentProof {
    evidence: Uuid,
    settlement: Uuid,
    applied: i128,
    original: i128,
    channel: bool,
    instruction: Option<Uuid>,
}

fn payment_proof(
    observations: Observations<'_>,
    debit: Uuid,
    mut cutoff: LedgerCutoff,
    direction: &str,
) -> Option<PaymentProof> {
    let (evidence, response) = observations.iter().find(|(source, _)| {
        source.call.tool == Tool::FinanceSettlementEvidence
            && id(&source.call.args["settlement_id"]) == Some(debit)
    })?;
    let settlement = payload(response);
    cutoff.verify(settlement)?;
    if response["coverage"] != "complete"
        || id(&settlement["settlement_id"]) != Some(debit)
        || settlement["simulated"] != false
        || settlement["status"] != "posted"
        || settlement["direction"] != direction
        || settlement["book"] != "supplier"
        || settlement["currency"] != "CNY"
        || !matches!(
            settlement["source"].as_str(),
            Some("bank" | "cash" | "payment")
        )
    {
        return None;
    }
    let applied = integer(&settlement["applied_minor"])?;
    let original = integer(&settlement["amount_minor"])?;
    (applied >= 0 && applied <= original).then_some(PaymentProof {
        evidence: evidence.id,
        settlement: debit,
        applied,
        original,
        channel: settlement["source"] == "payment",
        instruction: id(&settlement["instruction_id"]),
    })
}

fn active_allocations(rows: Vec<&Value>) -> Option<Vec<(&Value, i128)>> {
    let mut active = BTreeMap::new();
    let mut reversed = BTreeMap::new();
    for row in rows {
        let amount = integer(&row["amount_minor"])?;
        if amount <= 0 {
            return None;
        }
        let (entries, key) = match row["direction"].as_str()? {
            "forward" => (&mut active, "allocation_id"),
            "reverse" => (&mut reversed, "reverses_allocation_id"),
            _ => return None,
        };
        if entries.insert(id(&row[key])?, (row, amount)).is_some() {
            return None;
        }
    }
    for (original, (row, amount)) in reversed {
        let (forward, booked) = active.remove(&original)?;
        if amount != booked
            || row["debit"] != forward["debit"]
            || row["credit"] != forward["credit"]
        {
            return None;
        }
    }
    Some(active.into_values().collect())
}

fn receipt_refunds(
    observations: Observations<'_>,
    item: Uuid,
    credit: &ReturnCredit,
    partner: Uuid,
    cutoff: &mut LedgerCutoff,
    dependencies: &mut BTreeSet<Uuid>,
    refunds: &BTreeMap<Uuid, i128>,
) -> Option<BTreeMap<Uuid, i128>> {
    let rows = finance_rows(
        observations,
        Tool::FinanceAllocationTrace,
        "item_id",
        item,
        dependencies,
        cutoff,
    )?;
    if rows.iter().any(|row| {
        id(&row["debit_item_id"]) != Some(item)
            || row["debit"]["kind"] != "open_item"
            || id(&row["debit"]["id"]) != Some(item)
            || id(&row["partner_id"]) != Some(partner)
            || row["book"] != "supplier"
            || row["currency"] != "CNY"
    }) {
        return None;
    }
    let mut updated = refunds.clone();
    let mut total = 0_i128;
    for (row, amount) in active_allocations(rows)? {
        let target = id(&row["credit"]["id"])?;
        if id(&row["credit_item_id"]) != Some(target) {
            return None;
        }
        match row["credit"]["kind"].as_str()? {
            "open_item" if target == credit.original_item => {}
            "settlement" => {
                let proof = payment_proof(observations, target, *cutoff, "in")?;
                if proof.channel {
                    return None;
                }
                let refunded = updated.entry(target).or_default();
                *refunded = refunded.checked_add(amount)?;
                if *refunded > proof.applied {
                    return None;
                }
                dependencies.insert(proof.evidence);
                total = total.checked_add(amount)?;
            }
            _ => return None,
        }
    }
    (total == credit.available_minor).then_some(updated)
}

fn channel_confirmation(
    observations: Observations<'_>,
    proof: &PaymentProof,
    partner: Uuid,
) -> Option<[Uuid; 2]> {
    let instruction = proof.instruction?;
    let find = |tool| {
        observations.iter().find(|(source, result)| {
            source.call.tool == tool
                && id(&source.call.args["instruction_id"]) == Some(instruction)
                && result["coverage"] == "complete"
        })
    };
    let (finance, entry) = find(Tool::FinanceInstructionStatus)?;
    let (payment, response) = find(Tool::PaymentOperationStatus)?;
    let entry = payload(entry);
    let result = payload(response);
    let operation = id(&entry["operation_id"])?;
    let status = result
        .get("effective_status")
        .filter(|value| !value.is_null())
        .unwrap_or(&result["status"]);
    let confirmed_at = timestamp(&result["confirmed_at"])?;
    let read_at = timestamp(&response["read_at"])?;
    (id(entry.get("id").unwrap_or(&entry["instruction_id"])) == Some(instruction)
        && id(&entry["settlement_id"]) == Some(proof.settlement)
        && id(&entry["partner_id"]) == Some(partner)
        && entry["kind"] == "payout"
        && entry["status"] == "succeeded"
        && entry["currency"] == "CNY"
        && integer(&entry["amount_minor"]) == Some(proof.original)
        && id(&result["instruction_id"]) == Some(instruction)
        && id(&result["operation_id"]) == Some(operation)
        && result["kind"] == "payout"
        && status == "succeeded"
        && result["simulated"] == false
        && result["currency"] == "CNY"
        && integer(&result["confirmed_amount_minor"]) == Some(proof.original)
        && confirmed_at <= read_at)
        .then_some([finance.id, payment.id])
}

/// Derive balances only after all booked source rows and active allocations match.
pub struct Conclusion {
    pub facts: Vec<Fact>,
    pub gap: Option<&'static str>,
}

pub fn conclusion(observations: Observations<'_>) -> Option<Conclusion> {
    let (order, report) = observations
        .iter()
        .find(|(source, _)| source.call.tool == Tool::OrderFulfillment)?;
    if report["coverage"] != "complete"
        || report["order_kind"] != "purchase"
        || report["currency"] != "CNY"
    {
        return None;
    }
    let partner = id(&report["partner_id"])?;
    let at = timestamp(&order.call.args["as_of"]);
    if at.is_some() && timestamp(&report["as_of"]) != at {
        return None;
    }
    let mut cutoff = LedgerCutoff { at, snapshot: None };
    let mut dependencies = BTreeSet::from([order.id]);
    let mut complete_order = true;
    let mut expected = BTreeMap::new();
    let mut order_lines = BTreeSet::new();
    let mut ordered = BTreeMap::new();
    for line in report["rows"].as_array()? {
        let line_id = id(&line["line_id"])?;
        if !order_lines.insert(line_id) {
            return None;
        }
        let postings = line["postings"].as_array()?;
        if at.is_some() {
            ordered.insert(line_id, quantity(&line["ordered_qty"])?);
        } else {
            if has_quantity(&line["remaining_qty"])? || has_quantity(&line["closed_qty"])? {
                complete_order = false;
            }
            if has_quantity(&line["fulfilled_qty"])? && postings.is_empty() {
                return None;
            }
        }
        for posting in postings {
            let kind = posting["kind"].as_str()?;
            if !matches!(kind, "receipt" | "purchase_return") {
                return None;
            }
            let posted_quantity = if let Some(at) = at {
                if timestamp(&posting["posted_at"])? >= at {
                    return None;
                }
                Some(quantity(&posting["base_qty"])?)
            } else {
                match posting["finance_status"].as_str()? {
                    "booked" => {}
                    "pending" | "needs_review" if kind == "receipt" => {
                        complete_order = false;
                        continue;
                    }
                    _ => return None,
                }
                None
            };
            let original = if kind == "purchase_return" {
                Some(id(&posting["original_line_id"])?)
            } else {
                None
            };
            if expected
                .entry(id(&posting["posting_id"])?)
                .or_insert_with(BTreeMap::new)
                .insert(
                    id(&posting["line_id"])?,
                    TradeLine {
                        order_line: line_id,
                        kind: kind.into(),
                        original,
                        quantity: posted_quantity,
                    },
                )
                .is_some()
            {
                return None;
            }
        }
    }
    let mut payables = BTreeMap::new();
    let mut returns = BTreeMap::new();
    for (posting, expected) in expected {
        let rows = finance_rows(
            observations,
            Tool::FinanceOpenItems,
            "posting_id",
            posting,
            &mut dependencies,
            &mut cutoff,
        )?;
        let mut seen = BTreeSet::new();
        for row in rows {
            let source_line = id(&row["line_id"])?;
            let line = expected.get(&source_line)?;
            if row["currency"] != "CNY"
                || id(&row["posting_id"]) != Some(posting)
                || id(&row["partner_id"]) != Some(partner)
                || row["source_system"] != "psi"
                || id(&row["order_line_id"]) != Some(line.order_line)
                || row["entry_type"] != line.kind
                || row["book"] != "supplier"
                || !seen.insert(source_line)
            {
                return None;
            }
            let original = integer(&row["original_minor"])?;
            let applied = integer(&row["applied_minor"])?;
            let remaining = integer(&row["unapplied_minor"])?;
            if original <= 0
                || applied < 0
                || remaining < 0
                || applied.checked_add(remaining)? != original
            {
                return None;
            }
            let item = id(&row["item_id"])?;
            match (line.original, row["direction"].as_str()?) {
                (None, "credit") if line.kind == "receipt" => {
                    if let Some(qty) = line.quantity {
                        let remaining = ordered.get_mut(&line.order_line)?;
                        *remaining = remaining.checked_sub(qty)?;
                        if *remaining < 0 {
                            return None;
                        }
                    }
                    if payables
                        .insert(
                            item,
                            Payable {
                                source_line,
                                original_minor: original,
                                applied_minor: applied,
                                remaining_minor: remaining,
                            },
                        )
                        .is_some()
                    {
                        return None;
                    }
                }
                (Some(source_line), "debit") if line.kind == "purchase_return" => {
                    if returns
                        .insert(
                            item,
                            ReturnCredit {
                                source_line,
                                original_item: id(&row["original_item_id"])?,
                                available_minor: applied,
                                remaining_minor: remaining,
                            },
                        )
                        .is_some()
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        if seen.len() != expected.len() {
            if at.is_none() {
                return None;
            }
            complete_order = false;
        }
    }
    complete_order &= ordered.values().all(|qty| *qty == 0);
    if payables.is_empty()
        || returns.values().any(|item| {
            payables
                .get(&item.original_item)
                .is_none_or(|receipt| receipt.source_line != item.source_line)
        })
    {
        return None;
    }
    let mut paid = 0_i128;
    let mut offset = 0_i128;
    let mut outstanding = 0_i128;
    let mut ordered_payable = 0_i128;
    let mut payments = BTreeMap::new();
    let mut channel_receipt = false;
    let mut channel_pending = false;
    let mut confirmed_channel = 0_i128;
    let mut channel_dependencies = BTreeSet::new();
    let mut unverified = 0_i128;
    for (item, payable) in payables {
        let rows = finance_rows(
            observations,
            Tool::FinanceAllocationTrace,
            "item_id",
            item,
            &mut dependencies,
            &mut cutoff,
        )?;
        for row in &rows {
            if id(&row["credit_item_id"]) != Some(item)
                || row["credit"]["kind"] != "open_item"
                || id(&row["credit"]["id"]) != Some(item)
                || id(&row["partner_id"]) != Some(partner)
                || row["book"] != "supplier"
                || row["currency"] != "CNY"
            {
                return None;
            }
        }
        let mut matched = 0_i128;
        for (row, amount) in active_allocations(rows)? {
            let debit = id(&row["debit"]["id"])?;
            match row["debit"]["kind"].as_str()? {
                "open_item" => {
                    let credit = returns.get_mut(&debit)?;
                    if credit.original_item != item || credit.available_minor < amount {
                        return None;
                    }
                    credit.available_minor -= amount;
                    offset = offset.checked_add(amount)?;
                }
                "settlement" => {
                    if let Some(proof) = payment_proof(observations, debit, cutoff, "out") {
                        let total = payments.entry(debit).or_insert(0_i128);
                        *total = total.checked_add(amount)?;
                        if *total > proof.applied {
                            return None;
                        }
                        dependencies.insert(proof.evidence);
                        channel_receipt |= proof.channel;
                        if proof.channel {
                            if at.is_none()
                                && let Some(evidence) =
                                    channel_confirmation(observations, &proof, partner)
                            {
                                channel_dependencies.extend(evidence);
                                confirmed_channel = confirmed_channel.checked_add(amount)?;
                            } else {
                                channel_pending = true;
                            }
                        }
                        paid = paid.checked_add(amount)?;
                    } else if at.is_some() {
                        unverified = unverified.checked_add(amount)?;
                    } else {
                        return None;
                    }
                }
                _ => return None,
            }
            matched = matched.checked_add(amount)?;
        }
        if matched != payable.applied_minor {
            return None;
        }
        outstanding = outstanding.checked_add(payable.remaining_minor)?;
        ordered_payable = ordered_payable.checked_add(payable.original_minor)?;
    }
    let mut verified_refunds = BTreeMap::new();
    let mut refund_dependencies = BTreeSet::new();
    let mut outstanding_credits = 0_i128;
    let mut unverified_refunds = 0_i128;
    for (item, credit) in returns {
        outstanding_credits = outstanding_credits.checked_add(credit.remaining_minor)?;
        if credit.available_minor == 0 {
            continue;
        }
        let mut refund_cutoff = cutoff;
        let mut proof = BTreeSet::new();
        if let Some(updated) = receipt_refunds(
            observations,
            item,
            &credit,
            partner,
            &mut refund_cutoff,
            &mut proof,
            &verified_refunds,
        ) {
            verified_refunds = updated;
            refund_dependencies.extend(proof);
        } else {
            unverified_refunds = unverified_refunds.checked_add(credit.available_minor)?;
        }
    }
    let status = match (
        complete_order,
        outstanding,
        paid,
        offset,
        channel_pending,
        unverified,
    ) {
        (true, 0, _, _, _, 1..) => "账面已结清，历史付款凭证待核实",
        (true, 0, 1.., 0, false, 0) => "已付清",
        (true, 0, 0, 1.., _, 0) => "已通过退货抵扣结清",
        (true, 0, 1.., 1.., false, 0) => "已通过实付和退货抵扣结清",
        (true, 0, 1.., _, true, 0) => "账面已结清，渠道执行待独立核实",
        (true, 1.., _, _, _, _) => "仍有应付未核销",
        (false, 0, _, _, _, 1..) => "仅已入账部分账面结清，历史付款凭证待核实",
        (false, 0, _, _, _, 0) => "仅已入账部分结清",
        (false, 1.., _, _, _, _) => "已入账部分仍有应付未核销",
        _ => return None,
    };
    let scope = if complete_order {
        "本单"
    } else {
        "已入账部分"
    };
    let dependencies: Vec<_> = dependencies.into_iter().collect();
    let fact = |label: String, value: String, unit: Option<String>| Fact {
        label,
        value,
        unit,
        evidence_id: order.id,
        dependencies: dependencies.clone(),
        cost: false,
    };
    let payment_label = if channel_receipt {
        "付款凭证已核销"
    } else {
        "已核销实付"
    };
    let mut conclusion = fact("采购款结论".into(), status.into(), None);
    if !channel_pending && matches!(status, "已付清" | "已通过实付和退货抵扣结清") {
        conclusion
            .dependencies
            .extend(channel_dependencies.iter().copied());
    }
    let mut facts = vec![
        conclusion,
        fact(
            format!("{scope}应付原额"),
            format_yuan(ordered_payable),
            Some("元".into()),
        ),
        fact(
            format!("{scope}退货抵扣"),
            format_yuan(offset),
            Some("元".into()),
        ),
        fact(
            format!("{scope}未核销应付"),
            format_yuan(outstanding),
            Some("元".into()),
        ),
    ];
    if unverified == 0 || paid > 0 {
        facts.insert(
            2,
            fact(
                format!("{scope}{payment_label}"),
                format_yuan(paid),
                Some("元".into()),
            ),
        );
    }
    if unverified > 0 {
        facts.push(fact(
            format!("{scope}凭证待核实的账面核销"),
            format_yuan(unverified),
            Some("元".into()),
        ));
    }
    if confirmed_channel > 0 {
        let mut confirmed = fact(
            format!("{scope}渠道确认并核销"),
            format_yuan(confirmed_channel),
            Some("元".into()),
        );
        confirmed.dependencies.extend(channel_dependencies);
        facts.push(confirmed);
    }
    let refunded = verified_refunds
        .values()
        .try_fold(0_i128, |sum, amount| sum.checked_add(*amount))?;
    if refunded > 0 {
        let mut refund = fact(
            format!("{scope}供应商返款已到账并核销"),
            format_yuan(refunded),
            Some("元".into()),
        );
        refund.dependencies.extend(refund_dependencies);
        facts.push(refund);
    }
    if outstanding_credits > 0 {
        facts.push(fact(
            format!("{scope}未核销退供贷项"),
            format_yuan(outstanding_credits),
            Some("元".into()),
        ));
    }
    if unverified_refunds > 0 {
        facts.push(fact(
            format!("{scope}退供已核销但返款凭证待核实"),
            format_yuan(unverified_refunds),
            Some("元".into()),
        ));
    }
    let gap = if unverified > 0 {
        Some("历史付款凭证覆盖不足，待核实金额按账面核销列示。")
    } else if !complete_order {
        Some("整单还有待履约、关闭余量或待入账记录，金额只覆盖已入账部分。")
    } else if channel_pending {
        Some("渠道执行仍待独立核实。")
    } else {
        None
    };
    Some(Conclusion { facts, gap })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::business::Call;
    use serde_json::json;

    #[test]
    fn supplier_refund_requires_the_related_incoming_settlement_and_active_allocation() {
        let item = Uuid::new_v4();
        let payable = Uuid::new_v4();
        let partner = Uuid::new_v4();
        let settlement = Uuid::new_v4();
        let allocation = Uuid::new_v4();
        let row = json!({
            "allocation_id":allocation, "direction":"forward", "book":"supplier",
            "currency":"CNY", "partner_id":partner, "amount_minor":"2400",
            "debit_item_id":item, "credit_item_id":settlement,
            "debit":{"kind":"open_item","id":item},
            "credit":{"kind":"settlement","id":settlement},
        });
        let mut observed = vec![
            observation(
                Tool::FinanceAllocationTrace,
                json!({"item_id":item}),
                json!({"coverage":"complete","data":{"items":[row]}}),
            ),
            observation(
                Tool::FinanceSettlementEvidence,
                json!({"settlement_id":settlement}),
                json!({"coverage":"complete","data":{
                    "settlement_id":settlement,"status":"posted","direction":"in","book":"supplier",
                    "currency":"CNY","source":"bank","amount_minor":"2400","applied_minor":"2400","simulated":false
                }}),
            ),
        ];
        let credit = ReturnCredit {
            source_line: Uuid::new_v4(),
            original_item: payable,
            available_minor: 2400,
            remaining_minor: 0,
        };
        let check = |observations: Observations<'_>| {
            receipt_refunds(
                observations,
                item,
                &credit,
                partner,
                &mut LedgerCutoff {
                    at: None,
                    snapshot: None,
                },
                &mut BTreeSet::new(),
                &BTreeMap::new(),
            )
        };
        assert_eq!(check(&observed).unwrap()[&settlement], 2400);
        observed[1].1["data"]["direction"] = json!("out");
        assert!(check(&observed).is_none());
        observed[1].1["data"]["direction"] = json!("in");
        let mut reversed = observed[0].1["data"]["items"][0].clone();
        reversed["direction"] = json!("reverse");
        reversed["reverses_allocation_id"] = json!(allocation);
        observed[0].1["data"]["items"]
            .as_array_mut()
            .unwrap()
            .push(reversed);
        assert!(check(&observed).is_none());
    }

    fn observation(tool: Tool, args: Value, body: Value) -> (Evidence, Value) {
        (
            Evidence {
                id: Uuid::new_v4(),
                call: Call { tool, args },
                read_at: chrono::Utc::now(),
                source_watermark: None,
                snapshot: None,
                window: None,
                cutoff: None,
                period_role: None,
                warehouses: vec![],
                warehouse_scope: None,
                warehouse_labels: Vec::new(),
                consistency: None,
                has_more_finance_rows: None,
                target: None,
            },
            body,
        )
    }

    #[test]
    fn cannot_turn_a_simulated_or_missing_receipt_into_payment_in_full() {
        let partner = Uuid::new_v4();
        let line = Uuid::new_v4();
        let post = Uuid::new_v4();
        let source_line = Uuid::new_v4();
        let payable = Uuid::new_v4();
        let settlement = Uuid::new_v4();
        let mut observations = vec![
            observation(
                Tool::OrderFulfillment,
                json!({}),
                json!({
                    "coverage":"complete","order_kind":"purchase","currency":"CNY","partner_id":partner,
                    "rows":[{"remaining_qty":"0.000000","closed_qty":"0","fulfilled_qty":"1","line_id":line,"postings":[
                        {"posting_id":post,"line_id":source_line,"kind":"receipt","finance_status":"booked"}
                    ]}]
                }),
            ),
            observation(
                Tool::FinanceOpenItems,
                json!({"posting_id":post}),
                json!({
                    "coverage":"complete","data":{"items":[{"line_id":source_line,"order_line_id":line,"posting_id":post,"partner_id":partner,
                        "source_system":"psi","entry_type":"receipt","direction":"credit","book":"supplier",
                        "currency":"CNY","item_id":payable,"original_minor":"7200","applied_minor":"7200","unapplied_minor":"0"}]}
                }),
            ),
            observation(
                Tool::FinanceAllocationTrace,
                json!({"item_id":payable}),
                json!({
                    "coverage":"complete","data":{"items":[{"allocation_id":Uuid::new_v4(),"direction":"forward",
                        "amount_minor":"7200","book":"supplier","currency":"CNY","credit_item_id":payable,"partner_id":partner,
                        "credit":{"kind":"open_item","id":payable},"debit":{"kind":"settlement","id":settlement}}]}
                }),
            ),
        ];
        assert!(conclusion(&observations).is_none());
        observations.push(observation(
            Tool::FinanceSettlementEvidence,
            json!({"settlement_id":settlement}),
            json!({
                "coverage":"complete","data":{"source":"bank","status":"posted","simulated":false,"settlement_id":settlement,
                    "direction":"out","book":"supplier","currency":"CNY","amount_minor":"10000","applied_minor":"7200"}
            }),
        ));
        let verified = conclusion(&observations).unwrap();
        assert_eq!(verified.facts[0].value, "已付清");
        assert_eq!(verified.facts[0].dependencies.len(), 4);
        assert_eq!(verified.facts[2].value, "72.00");

        let mut online = observations.clone();
        let instruction = Uuid::new_v4();
        let operation = Uuid::new_v4();
        online[3].1["data"]["source"] = json!("payment");
        online[3].1["data"]["instruction_id"] = json!(instruction);
        assert_eq!(
            conclusion(&online).unwrap().facts[0].value,
            "账面已结清，渠道执行待独立核实"
        );
        online.push(observation(Tool::FinanceInstructionStatus, json!({"instruction_id":instruction}), json!({
            "coverage":"complete", "data": {"instruction_id":instruction,"settlement_id":settlement,
            "operation_id":operation,"partner_id":partner,"kind":"payout","status":"succeeded","currency":"CNY","amount_minor":"10000"}
        })));
        online.push(observation(Tool::PaymentOperationStatus, json!({"instruction_id":instruction}), json!({
            "coverage":"complete","read_at":"2026-11-28T02:00:00Z","instruction_id":instruction,"operation_id":operation,
            "kind":"payout","status":"succeeded","simulated":false,"currency":"CNY",
            "confirmed_amount_minor":"10000","confirmed_at":"2026-11-28T01:00:00Z"
        })));
        let confirmed = conclusion(&online).unwrap();
        assert_eq!(confirmed.facts[0].value, "已付清");
        assert_eq!(confirmed.facts[0].dependencies.len(), 6);
        assert_eq!(
            confirmed
                .facts
                .iter()
                .find(|fact| fact.label.ends_with("渠道确认并核销"))
                .unwrap()
                .value,
            "72.00"
        );
        assert!(
            !confirmed
                .facts
                .iter()
                .find(|fact| fact.label.ends_with("未核销应付"))
                .unwrap()
                .dependencies
                .contains(&online[5].0.id)
        );
        for (field, wrong) in [
            ("operation_id", json!(Uuid::new_v4())),
            ("kind", json!("refund")),
            ("coverage", json!("partial")),
            ("simulated", json!(true)),
            ("confirmed_amount_minor", json!("7200")),
            ("confirmed_at", json!("2026-11-28T03:00:00Z")),
        ] {
            let mut invalid = online.clone();
            invalid[5].1[field] = wrong;
            let pending = conclusion(&invalid).unwrap();
            assert_eq!(
                pending.facts[0].value, "账面已结清，渠道执行待独立核实",
                "{field}"
            );
            assert!(pending.gap.is_some());
        }

        let mut historical = observations.clone();
        let at = "2026-11-28T00:00:00Z";
        let snapshot = Uuid::new_v4();
        historical[0].0.call.args["as_of"] = json!(at);
        historical[0].1["as_of"] = json!(at);
        historical[0].1["rows"][0]["ordered_qty"] = json!("1");
        let posting = &mut historical[0].1["rows"][0]["postings"][0];
        posting["base_qty"] = json!("1");
        posting["posted_at"] = json!("2026-11-27T00:00:00Z");
        for (evidence, response) in &mut historical[1..] {
            evidence.call.args["as_of"] = json!(at);
            response["data"]["mode"] = json!("historical");
            response["data"]["cutoff"] = json!(at);
            response["data"]["snapshot_id"] = json!(snapshot);
        }
        let verified_history = conclusion(&historical).unwrap();
        assert_eq!(verified_history.facts[0].value, "已付清");
        historical[3].1["data"]["snapshot_id"] = json!(Uuid::new_v4());
        for incomplete in [&historical[..], &historical[..3]] {
            let historical_balance = conclusion(incomplete).unwrap();
            assert_eq!(
                historical_balance.facts[0].value,
                "账面已结清，历史付款凭证待核实"
            );
            assert!(historical_balance.gap.is_some());
            assert!(
                historical_balance
                    .facts
                    .iter()
                    .any(|item| item.label.ends_with("凭证待核实的账面核销")
                        && item.value == "72.00")
            );
            assert!(
                !historical_balance
                    .facts
                    .iter()
                    .any(|item| item.label.ends_with("已核销实付"))
            );
        }
        historical[2].1["data"]["snapshot_id"] = json!(Uuid::new_v4());
        assert!(conclusion(&historical).is_none());

        let other_item = Uuid::new_v4();
        let other_line = Uuid::new_v4();
        let mut overcounted = observations.clone();
        let mut other_posting = overcounted[0].1["rows"][0]["postings"][0].clone();
        other_posting["line_id"] = json!(other_line);
        overcounted[0].1["rows"][0]["postings"]
            .as_array_mut()
            .unwrap()
            .push(other_posting);
        let mut other_row = overcounted[1].1["data"]["items"][0].clone();
        other_row["line_id"] = json!(other_line);
        other_row["item_id"] = json!(other_item);
        overcounted[1].1["data"]["items"]
            .as_array_mut()
            .unwrap()
            .push(other_row);
        let mut other_trace = overcounted[2].clone();
        other_trace.0.call.args["item_id"] = json!(other_item);
        other_trace.1["data"]["items"][0]["credit_item_id"] = json!(other_item);
        other_trace.1["data"]["items"][0]["credit"]["id"] = json!(other_item);
        overcounted.push(other_trace);
        assert!(conclusion(&overcounted).is_none());

        observations[3].1["data"]["simulated"] = json!(true);
        assert!(conclusion(&observations).is_none());
    }

    #[test]
    fn reconciles_return_credit_and_limits_partial_orders() {
        let partner = Uuid::new_v4();
        let line = Uuid::new_v4();
        let receipt_post = Uuid::new_v4();
        let return_post = Uuid::new_v4();
        let receipt_line = Uuid::new_v4();
        let return_line = Uuid::new_v4();
        let receipt = Uuid::new_v4();
        let credit = Uuid::new_v4();
        let mut observations = vec![observation(
            Tool::OrderFulfillment,
            json!({}),
            json!({
                "coverage":"complete","order_kind":"purchase","currency":"CNY","partner_id":partner,
                "rows":[{"remaining_qty":"0","closed_qty":"0","fulfilled_qty":"1","line_id":line,"postings":[
                    {"posting_id":receipt_post,"line_id":receipt_line,"kind":"receipt","finance_status":"booked"},
                    {"posting_id":return_post,"line_id":return_line,"kind":"purchase_return","finance_status":"booked","original_line_id":receipt_line}
                ]}]
            }),
        )];
        for (post, source, item, kind, direction, original) in [
            (
                receipt_post,
                receipt_line,
                receipt,
                "receipt",
                "credit",
                None,
            ),
            (
                return_post,
                return_line,
                credit,
                "purchase_return",
                "debit",
                Some(receipt),
            ),
        ] {
            observations.push(observation(Tool::FinanceOpenItems,json!({"posting_id":post}),json!({
                "coverage":"complete","data":{"items":[{"line_id":source,"order_line_id":line,"posting_id":post,"partner_id":partner,
                    "source_system":"psi","entry_type":kind,"direction":direction,"book":"supplier","currency":"CNY",
                    "item_id":item,"original_item_id":original,"original_minor":"7200","applied_minor":"7200","unapplied_minor":"0"}]}
            })));
        }
        let allocation = json!({"allocation_id":Uuid::new_v4(),"direction":"forward","partner_id":partner,
            "amount_minor":"7200","book":"supplier","currency":"CNY","credit_item_id":receipt,
            "credit":{"kind":"open_item","id":receipt},"debit":{"kind":"open_item","id":credit}});
        observations.push(observation(
            Tool::FinanceAllocationTrace,
            json!({"item_id":receipt}),
            json!({
                "coverage":"complete","data":{"items":[],"next_cursor":"next-page"}
            }),
        ));
        assert!(conclusion(&observations).is_none());
        observations.push(observation(
            Tool::FinanceAllocationTrace,
            json!({"item_id":receipt,"cursor":"next-page"}),
            json!({
                "coverage":"complete","data":{"items":[allocation]}
            }),
        ));
        let verified = conclusion(&observations).unwrap();
        assert_eq!(verified.facts[0].value, "已通过退货抵扣结清");
        assert_eq!(verified.facts[2].value, "0.00");
        assert_eq!(verified.facts[3].value, "72.00");
        assert_eq!(verified.facts[0].dependencies.len(), 5);
        observations[0].1["rows"][0]["remaining_qty"] = json!("2");
        assert_eq!(
            conclusion(&observations).unwrap().facts[0].value,
            "仅已入账部分结清"
        );
        observations[0].1["rows"][0]["postings"][1]["original_line_id"] = json!(Uuid::new_v4());
        assert!(conclusion(&observations).is_none());
    }
}
