use serde_json::Value;
use std::collections::BTreeMap;
use trade_scan::{Posting, PostingLine};

pub enum Finding {
    Matched,
    Pending,
    Difference(&'static str),
}

fn payload(value: &Option<String>) -> Option<Value> {
    serde_json::from_str(value.as_ref()?).ok()
}

fn same_line(a: &PostingLine, b: &PostingLine, booked: bool) -> bool {
    a.line_id == b.line_id
        && a.doc_id == b.doc_id
        && a.order_line_id == b.order_line_id
        && a.original_line_id == b.original_line_id
        && a.partner_id == b.partner_id
        && a.currency == b.currency
        && a.entry_type == b.entry_type
        && a.due_on == b.due_on
        && a.amount_minor == b.amount_minor
        && a.cost_minor == b.cost_minor
        && b.entry_id.is_some()
        && (!booked || a.entry_id == b.entry_id)
}

fn receipt_matches(ledger: &Posting) -> bool {
    let Some(body) = payload(&ledger.receipt_payload_json) else {
        return false;
    };
    if body["posting_id"] != ledger.posting_id
        || body["aggregate_version"].as_i64() != ledger.aggregate_version
        || body["correlation_id"].as_str().is_none_or(str::is_empty)
    {
        return false;
    }
    if ledger.status == "rejected" {
        return body["code"].as_str().is_some_and(|s| !s.is_empty());
    }
    let Some(entries) = body["entries"].as_array() else {
        return false;
    };
    let by_line: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|entry| Some((entry["line_id"].as_str()?, entry)))
        .collect();
    entries.len() == ledger.lines.len()
        && by_line.len() == entries.len()
        && ledger.lines.iter().all(|line| {
            by_line.get(line.line_id.as_str()).is_some_and(|e| {
                e["entry_id"].as_str() == line.entry_id.as_deref()
                    && e["amount_minor"]
                        .as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                        == Some(line.amount_minor)
                    && e["currency"] == line.currency
                    && e["entry_type"] == line.entry_type
            })
        })
}

pub fn compare(psi: Option<&Posting>, finance: Option<&Posting>) -> Finding {
    use Finding::*;
    if finance.is_some_and(|f| f.status == "orphan_entries") {
        return Difference("FINANCE_UNASSIGNED_ENTRIES");
    }
    let Some(p) = psi else {
        return Difference("PSI_GENERATION_MISSING");
    };
    let Some(f) = finance else {
        return if p.status == "pending" {
            Pending
        } else {
            Difference("FINANCE_GENERATION_MISSING")
        };
    };
    if f.status == "inconsistent" {
        return Difference("FINANCE_EVIDENCE_INCONSISTENT");
    }
    if p.source_event_id.is_none() || p.source_event_id != f.source_event_id {
        return Difference("SOURCE_EVENT_MISMATCH");
    }
    let original = payload(&p.submitted_payload_json);
    if original.is_none() || original != payload(&f.submitted_payload_json) {
        return Difference("SUBMITTED_TRADE_MISMATCH");
    }
    if matches!(f.status.as_str(), "pending" | "dead") {
        return Pending;
    }
    if !matches!(f.status.as_str(), "booked" | "rejected") || !receipt_matches(f) {
        return Difference("FINANCE_RECEIPT_MISMATCH");
    }
    if f.status == "booked"
        && (p.line_count == 0
            || p.line_count != f.line_count
            || p.total_minor != f.total_minor
            || p.lines.len() != f.lines.len()
            || !p
                .lines
                .iter()
                .zip(&f.lines)
                .all(|(a, b)| same_line(a, b, p.status == "booked")))
    {
        return Difference("TRADE_LINE_MISMATCH");
    }
    if p.status == "pending" {
        return Pending;
    }
    if !matches!(
        (p.status.as_str(), f.status.as_str()),
        ("booked", "booked") | ("needs_review", "rejected")
    ) || p.receipt_event_id.is_none()
        || p.receipt_event_id != f.receipt_event_id
        || p.receipt_kind != f.receipt_kind
        || payload(&p.receipt_payload_json) != payload(&f.receipt_payload_json)
    {
        return Difference("TRADE_RECEIPT_MISMATCH");
    }
    Matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn zero_amount_entries_and_the_original_receipt_are_part_of_the_evidence() {
        let line = PostingLine {
            line_id: "gift".into(),
            entry_id: Some("entry".into()),
            currency: "CNY".into(),
            entry_type: "shipment".into(),
            cost_minor: 25,
            ..Default::default()
        };
        let receipt = json!({"posting_id":"p","aggregate_version":1,"correlation_id":"order",
            "entries":[{"line_id":"gift","entry_id":"entry","currency":"CNY","entry_type":"shipment","amount_minor":"0"}]});
        let source = Posting {
            posting_id: "p".into(),
            aggregate_version: Some(1),
            status: "booked".into(),
            source_event_id: Some("s".into()),
            receipt_event_id: Some("r".into()),
            receipt_kind: Some("FinanceEntryPosted.v1".into()),
            submitted_payload_json: Some("{\"posting_id\":\"p\"}".into()),
            receipt_payload_json: Some(receipt.to_string()),
            lines: vec![line],
            line_count: 1,
            total_minor: "0".into(),
            ..Default::default()
        };
        let mut finance = source.clone();
        assert!(matches!(
            compare(Some(&source), Some(&finance)),
            Finding::Matched
        ));
        finance.lines[0].cost_minor += 1;
        assert!(matches!(
            compare(Some(&source), Some(&finance)),
            Finding::Difference("TRADE_LINE_MISMATCH")
        ));
        let mut missing = source.clone();
        missing.lines.clear();
        missing.line_count = 0;
        assert!(matches!(
            compare(Some(&missing), Some(&source)),
            Finding::Difference("TRADE_LINE_MISMATCH")
        ));
        let mut other_receipt = source.clone();
        other_receipt.receipt_payload_json = Some(json!({"posting_id":"another"}).to_string());
        assert!(matches!(
            compare(Some(&other_receipt), Some(&source)),
            Finding::Difference("TRADE_RECEIPT_MISMATCH")
        ));
        let mut pending = source.clone();
        pending.status = "pending".into();
        pending.receipt_payload_json = None;
        pending.receipt_event_id = None;
        pending.lines[0].entry_id = None;
        assert!(matches!(
            compare(Some(&pending), Some(&source)),
            Finding::Pending
        ));
        assert!(matches!(compare(Some(&pending), None), Finding::Pending));
        assert!(matches!(
            compare(None, Some(&source)),
            Finding::Difference("PSI_GENERATION_MISSING")
        ));
    }
}
