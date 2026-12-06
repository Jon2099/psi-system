use super::*;

pub(super) fn fulfillment(
    check: &Validation<'_>,
    out: &mut CollectedEvidence,
) -> Result<(), Error> {
    let Validation {
        call,
        data,
        org,
        cutoff,
        ..
    } = *check;
    if data["order_id"] != call.args["order_id"] || data["order_kind"] != call.args["order_kind"] {
        return Err(Error::Unavailable);
    }
    let purchase = data["order_kind"] == "purchase";
    for row in rows(&data["rows"])
        .iter()
        .take(100)
        .filter(|_| cutoff.is_none())
    {
        let line = scalar(&row["line_no"]).ok_or(Error::Unavailable)?;
        let unit = row["base_unit"].as_str().ok_or(Error::Unavailable)?;
        out.add(
            format!("{line} 行 · {}", if purchase { "已收货" } else { "已发货" }),
            &inventory_quantity(&row["fulfilled_qty"])?,
            Some(unit),
            false,
        );
        out.add(
            format!("{line} 行 · 待履约"),
            &inventory_quantity(&row["remaining_qty"])?,
            Some(unit),
            false,
        );
        out.add(
            format!("{line} 行 · 已退回"),
            &inventory_quantity(&row["returned_qty"])?,
            Some(unit),
            false,
        );
        if !purchase && call.args["include_sales_documents"] == true {
            let documents = row["sales_documents"]
                .as_array()
                .ok_or(Error::Unavailable)?;
            for document in documents.iter().take(25) {
                let number = scalar(&document["doc_no"]).ok_or(Error::Unavailable)?;
                let quantity = inventory_quantity(&document["quantity"])?;
                match document["kind"].as_str() {
                    Some("sales_return") => {
                        out.add(
                            format!("退货单 {number} · 本次退回"),
                            &quantity,
                            Some(unit),
                            false,
                        );
                        out.add(
                            format!("退货单 {number} · 原发货单"),
                            &document["original_shipment_no"],
                            None,
                            false,
                        );
                    }
                    Some("shipment") => {
                        out.add(
                            format!("发货单 {number} · 实发"),
                            &quantity,
                            Some(unit),
                            false,
                        );
                    }
                    _ => return Err(Error::Unavailable),
                }
            }
            if documents.len() > 25 {
                out.missing
                    .push(format!("{line} 行仅展示前 25 项发货和退货明细。"));
            }
        }
    }
    if cutoff.is_none() && rows(&data["rows"]).len() > 100 {
        out.missing.push("仅展示前 100 行可见履约记录。".into());
    }
    if purchase {
        out.target = Some(Target {
            service: "psi-server".into(),
            kind: "purchase_order".into(),
            id: Uuid::parse_str(data["order_id"].as_str().unwrap())
                .map_err(|_| Error::Unavailable)?,
            org_id: org,
        });
    }
    Ok(())
}
