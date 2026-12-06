use super::*;

pub(super) fn operation_status(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation { call, payload, .. } = *check;
    if payload["instruction_id"] != call.args["instruction_id"]
        || payload["simulated"].as_bool().is_none()
    {
        return Err(Error::Unavailable);
    }
    if payload["simulated"] == true {
        out.add("渠道证据".into(), &json!("模拟回执，仅供联调"), None, false);
    } else {
        let status = payload
            .get("effective_status")
            .filter(|v| v.is_string())
            .unwrap_or(&payload["status"]);
        out.add("渠道执行状态".into(), &local_status(status), None, false);
        if payload["currency"] == "CNY" {
            out.add(
                "渠道请求金额".into(),
                &amount(&payload["requested_amount_minor"]),
                Some("元"),
                false,
            );
            if status == "succeeded" && timestamp(&payload["confirmed_at"]).is_some() {
                out.add(
                    "渠道确认金额".into(),
                    &amount(&payload["confirmed_amount_minor"]),
                    Some("元"),
                    false,
                );
                out.add("渠道确认时间".into(), &payload["confirmed_at"], None, false);
            }
        }
        if payload["status"] == "review" {
            out.add("渠道复核".into(), &json!("待复核"), None, false);
        }
    }
    Ok(())
}

pub(super) fn refund_summary(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        payload,
        ..
    } = *check;
    if payload["payment_id"] != call.args["payment_id"] || payload["simulated"].as_bool().is_none()
    {
        return Err(Error::Unavailable);
    }
    if payload["simulated"] == true {
        out.add("退款依据".into(), &json!("模拟回执，仅供联调"), None, false);
    } else {
        let currency = payload["currency"]
            .as_str()
            .filter(|code| code.len() == 3 && code.bytes().all(|ch| ch.is_ascii_uppercase()))
            .ok_or(Error::Unavailable)?;
        let has_more = match &payload["next_cursor"] {
            Value::Null => false,
            Value::String(cursor) if !cursor.is_empty() => true,
            _ => return Err(Error::Unavailable),
        };
        let balance = if data["coverage"] == "complete" {
            let paid = refund_minor(&payload["confirmed_amount_minor"])?;
            let refunded = refund_minor(&payload["refunded_minor"])?;
            let held = refund_minor(&payload["refund_held_minor"])?;
            let refundable = refund_minor(&payload["refundable_minor"])?;
            if paid == 0
                || (!payload["requested_amount_minor"].is_null()
                    && refund_minor(&payload["requested_amount_minor"])? < paid)
                || paid
                    .checked_sub(refunded)
                    .and_then(|remaining| remaining.checked_sub(held))
                    != Some(refundable)
            {
                return Err(Error::Unavailable);
            }
            if currency == "CNY" {
                for (label, minor) in [
                    ("原收款确认金额", paid),
                    ("累计实退", refunded),
                    ("退款在途占用", held),
                    ("当前可退额度", refundable),
                ] {
                    out.add(
                        label.into(),
                        &json!(format_yuan(minor.into())),
                        Some("元"),
                        false,
                    );
                }
            }
            Some((refunded, held))
        } else {
            None
        };
        let refunds = payload["refunds"].as_array().ok_or(Error::Unavailable)?;
        let mut seen = BTreeSet::new();
        let mut page_refunded = 0_i64;
        let mut page_held = 0_i64;
        for (index, row) in refunds.iter().enumerate() {
            let refund = row["refund_id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or(Error::Unavailable)?;
            let requested = refund_minor(&row["requested_amount_minor"])?;
            if !seen.insert(refund)
                || requested == 0
                || (!row["currency"].is_null() && row["currency"] != currency)
            {
                return Err(Error::Unavailable);
            }
            let status = row
                .get("effective_status")
                .filter(|value| !value.is_null())
                .unwrap_or(&row["status"]);
            let confirmed = match status.as_str() {
                Some("succeeded") => {
                    let confirmed = refund_minor(&row["confirmed_amount_minor"])?;
                    if confirmed == 0 || confirmed > requested {
                        return Err(Error::Unavailable);
                    }
                    page_refunded = page_refunded
                        .checked_add(confirmed)
                        .ok_or(Error::Unavailable)?;
                    Some(confirmed)
                }
                Some("accepted" | "processing" | "unknown" | "review") => {
                    page_held = page_held.checked_add(requested).ok_or(Error::Unavailable)?;
                    None
                }
                Some("failed") => None,
                _ => return Err(Error::Unavailable),
            };
            if index < 25 {
                let n = index + 1;
                out.add(
                    format!("退款 {n} · 渠道状态"),
                    &local_status(status),
                    None,
                    false,
                );
                if currency == "CNY"
                    && let Some(confirmed) = confirmed
                {
                    out.add(
                        format!("退款 {n} · 确认金额"),
                        &json!(format_yuan(confirmed.into())),
                        Some("元"),
                        false,
                    );
                }
            }
        }
        if let Some((refunded, held)) = balance
            && (page_refunded > refunded
                || page_held > held
                || (!has_more
                    && call.args["cursor"].is_null()
                    && (page_refunded, page_held) != (refunded, held)))
        {
            return Err(Error::Unavailable);
        }
        if has_more || refunds.len() > 25 {
            out.missing.push("仅展示首批退款记录。".into());
        }
    }
    Ok(())
}

pub(super) fn statement_differences(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation { call, payload, .. } = *check;
    if [
        "merchant_ref",
        "statement_date",
        "report_kind",
        "report_scope",
    ]
    .into_iter()
    .any(|key| payload[key] != call.args[key])
        || call
            .args
            .get("revision_id")
            .is_some_and(|v| *v != payload["revision_id"])
        || payload["simulated"].as_bool().is_none()
    {
        return Err(Error::Unavailable);
    }
    if payload["simulated"] == true {
        out.add("渠道账单".into(), &json!("模拟回执，仅供联调"), None, false);
    } else {
        if payload["revision_id"].is_null() {
            out.missing.push("渠道账单尚未生成有效版本。".into());
        } else {
            out.add("渠道账单日".into(), &payload["statement_date"], None, false);
            out.add("渠道账单版本".into(), &payload["revision_id"], None, false);
            for (index, row) in rows(&payload["items"]).iter().take(25).enumerate() {
                let n = index + 1;
                out.add(format!("差异 {n} · 原因"), &row["reason_code"], None, false);
                out.add(
                    format!("差异 {n} · 处置状态"),
                    &local_status(&row["status"]),
                    None,
                    false,
                );
                if row["currency"] == "CNY" {
                    out.add(
                        format!("差异 {n} · 账面金额"),
                        &amount(&row["expected_minor"]),
                        Some("元"),
                        false,
                    );
                    out.add(
                        format!("差异 {n} · 渠道金额"),
                        &amount(&row["actual_minor"]),
                        Some("元"),
                        false,
                    );
                }
            }
        }
        if !payload["next_cursor"].is_null() {
            out.missing.push("仅展示首批渠道账单差异。".into());
        }
    }
    Ok(())
}
