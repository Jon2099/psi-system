use super::*;

pub(super) fn open_items_aggregate(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        payload,
        ..
    } = *check;
    if data["coverage"] == "complete" {
        let (label, value, unit) = analysis::finance_fact(call, payload)?;
        out.add(label, &value, unit, false);
        for (label, value) in analysis::finance_extreme_facts(call, payload)? {
            out.add(label, &value, None, false);
        }
    }
    Ok(())
}

pub(super) fn open_items_and_differences(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        intent,
        payload,
        complete_last_page,
        ..
    } = *check;
    let list = payload["items"].as_array().ok_or(Error::Unavailable)?;
    for (index, row) in list.iter().enumerate() {
        if call.tool == Tool::FinanceOpenItems && !finance_open_row_matches(call, row) {
            return Err(Error::Unavailable);
        }
        if call.tool == Tool::FinanceAllocationTrace
            && row["debit_item_id"] != call.args["item_id"]
            && row["credit_item_id"] != call.args["item_id"]
        {
            return Err(Error::Unavailable);
        }
        let index = index + 1;
        let currency = row["currency"].as_str().filter(|v| *v == "CNY");
        if call.tool == Tool::FinanceDifferences {
            let status = match row["status"].as_str() {
                Some("open") => "待处理",
                Some("resolved") => "已处理",
                _ => "待核对",
            };
            let reason = match row["reason_code"].as_str() {
                Some("BANK_MATCH_NOT_BALANCED") => "银行匹配金额不平",
                Some("DUPLICATE_PAYMENT") => "疑似重复付款",
                Some("ALLOCATION_REVIEW_REQUIRED") => "核销需复核",
                Some("AMOUNT_MISMATCH") => "金额不一致",
                _ => "差异原因待核对",
            };
            out.add(format!("差异 {index} · 状态"), &json!(status), None, false);
            out.add(format!("差异 {index} · 原因"), &json!(reason), None, false);
            if currency.is_some() {
                out.add(
                    format!("差异 {index} · 预期金额"),
                    &amount(&row["expected_minor"]),
                    Some("元"),
                    false,
                );
                out.add(
                    format!("差异 {index} · 实际金额"),
                    &amount(&row["actual_minor"]),
                    Some("元"),
                    false,
                );
            }
            out.add(
                format!("差异 {index} · 差异编号"),
                &row["difference_id"],
                None,
                false,
            );
            continue;
        }
        if currency.is_some() {
            out.add(
                format!("记录 {index} · 未核销"),
                &amount(&row["unapplied_minor"]),
                Some("元"),
                false,
            );
            if call.tool == Tool::FinanceOpenItems {
                out.add(
                    format!("记录 {index} · 账面已核销"),
                    &amount(&row["applied_minor"]),
                    Some("元"),
                    false,
                );
            } else {
                out.add(
                    format!("记录 {index} · 核销金额"),
                    &amount(&row["amount_minor"]),
                    Some("元"),
                    false,
                );
            }
        } else if call.tool == Tool::FinanceAllocationTrace {
            out.add(
                format!("记录 {index} · 核销金额"),
                &row["amount_minor"],
                Some("分"),
                false,
            );
        }
        out.add(
            format!("记录 {index} · 状态"),
            &local_status(&row["status"]),
            None,
            false,
        );
        out.add(
            format!("记录 {index} · 差异类型"),
            &row["reason_code"],
            None,
            false,
        );
        out.add(
            format!("记录 {index} · 到期日"),
            &row["due_on"],
            None,
            false,
        );
    }
    if list.is_empty() && complete_last_page {
        let label = if call.args["cursor"].is_string() {
            "本页可见记录"
        } else {
            "可见记录"
        };
        out.add(label.into(), &json!("未找到"), None, false);
    }
    if !payload["next_cursor"].is_null()
        && !(intent == Some(Intent::Funds)
            && matches!(
                call.tool,
                Tool::FinanceOpenItems | Tool::FinanceAllocationTrace
            ))
    {
        out.missing
            .push("仅展示首批可见记录，请缩小查询范围。".into());
    }
    Ok(())
}

pub(super) fn settlement(check: &Validation<'_>, out: &mut CollectedEvidence) -> Result<(), Error> {
    let Validation { call, payload, .. } = *check;
    if payload["settlement_id"] != call.args["settlement_id"]
        || payload["simulated"].as_bool().is_none()
    {
        return Err(Error::Unavailable);
    }
    let source = match payload["source"].as_str() {
        Some("bank") => "银行",
        Some("cash") => "现金",
        Some("payment") => "渠道",
        Some("reversal") => "冲销",
        _ => return Err(Error::Unavailable),
    };
    out.add(
        "资金凭证状态".into(),
        &local_status(&payload["status"]),
        None,
        false,
    );
    if payload["simulated"] == true {
        out.add(
            "资金凭证来源".into(),
            &json!("模拟回执，仅供联调"),
            None,
            false,
        );
    } else if payload["status"] == "posted" && payload["currency"] == "CNY" {
        let label = if source == "冲销" {
            "资金冲销凭证金额".into()
        } else {
            format!(
                "{source}{}凭证金额",
                if payload["book"] == "supplier" {
                    "实付"
                } else {
                    "实收"
                }
            )
        };
        out.add(label, &amount(&payload["amount_minor"]), Some("元"), false);
        out.add(
            "凭证已核销".into(),
            &amount(&payload["applied_minor"]),
            Some("元"),
            false,
        );
    }
    Ok(())
}

pub(super) fn instruction(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call, org, payload, ..
    } = *check;
    let item = payload
        .get("id")
        .or_else(|| payload.get("instruction_id"))
        .ok_or(Error::Unavailable)?;
    if *item != call.args["instruction_id"] {
        return Err(Error::Unavailable);
    }
    out.target = Some(Target {
        service: "finance-server".into(),
        kind: "fund_instruction".into(),
        org_id: org,
        id: Uuid::parse_str(item.as_str().ok_or(Error::Unavailable)?)
            .map_err(|_| Error::Unavailable)?,
    });
    out.add(
        "财务资金指令状态".into(),
        &local_status(&payload["status"]),
        None,
        false,
    );
    if payload["currency"] == "CNY" {
        out.add(
            "指令金额".into(),
            &amount(&payload["amount_minor"]),
            Some("元"),
            false,
        );
        out.add(
            "账面已核销".into(),
            &amount(&payload["applied_minor"]),
            Some("元"),
            false,
        );
    }
    let channel = &payload["channel"];
    let refund_requested = call.args["include_refund_balance"] == true;
    if channel["simulated"] == true {
        out.add("渠道证据".into(), &json!("模拟回执，仅供联调"), None, false);
    } else if channel["coverage"] == "complete" && channel["simulated"] == false {
        out.add(
            "渠道执行状态".into(),
            &local_status(&channel["status"]),
            None,
            false,
        );
    } else if !refund_requested {
        out.missing.push(FINANCE_INSTRUCTION_CHANNEL_GAP.into());
    }
    if refund_requested {
        let balance = &channel["refund_balance"];
        if channel["coverage"] == "complete"
            && channel["simulated"].is_boolean()
            && balance["currency"] == "CNY"
        {
            balance["payment_id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or(Error::Unavailable)?;
            let paid = refund_minor(&balance["paid_minor"])?;
            let refunded = refund_minor(&balance["refunded_minor"])?;
            let held = refund_minor(&balance["refund_held_minor"])?;
            let refundable = refund_minor(&balance["refundable_minor"])?;
            if paid.checked_sub(refunded).and_then(|v| v.checked_sub(held)) != Some(refundable) {
                return Err(Error::Unavailable);
            }
            for (label, minor) in [
                ("累计已退", refunded),
                ("退款在途占用", held),
                ("当前可退款余额", refundable),
            ] {
                out.add(
                    label.into(),
                    &json!(format_yuan(minor.into())),
                    Some("元"),
                    false,
                );
            }
        } else {
            let reason = match channel["missing"].as_str() {
                Some("restricted") => "当前权限无法读取原收款的渠道可退余额，已保留账面指令信息。",
                Some("not_yet_observed") => "渠道尚未记录原收款的可退余额，已保留账面指令信息。",
                Some("source_unavailable") => "原收款的渠道余额来源暂不可用，已保留账面指令信息。",
                _ => "此指令暂无可核实的渠道可退余额，已保留账面指令信息。",
            };
            out.missing.push(reason.into());
        }
    }
    Ok(())
}
