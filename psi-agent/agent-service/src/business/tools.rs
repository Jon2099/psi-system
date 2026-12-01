use super::{Error, timestamp};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const MAX_IDS: usize = 200;
const MAX_PAGE: u64 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    PsiSelfOrganization,
    FinanceSelfOrganization,
    InventoryPeriodSummary,
    InventoryEvidencePage,
    InventoryLossRanking,
    InventoryCatalogueMatch,
    LotTrace,
    OrderFulfillment,
    PurchaseOrderCandidates,
    FinanceOpenItems,
    FinanceAllocationTrace,
    FinanceInstructionStatus,
    FinanceSettlementEvidence,
    FinanceDifferences,
    PsiMemberScope,
    FinanceMemberScope,
    AccountSelfStatus,
    AccountSubjectStatus,
    PaymentOperationStatus,
    PaymentRefundSummary,
    PaymentStatementDifferences,
}

impl Tool {
    pub fn reads_organization(self) -> bool {
        matches!(
            self,
            Self::PsiSelfOrganization | Self::FinanceSelfOrganization
        )
    }

    pub const ALL: [Self; 21] = [
        Self::PsiSelfOrganization,
        Self::FinanceSelfOrganization,
        Self::InventoryPeriodSummary,
        Self::InventoryEvidencePage,
        Self::InventoryLossRanking,
        Self::InventoryCatalogueMatch,
        Self::LotTrace,
        Self::OrderFulfillment,
        Self::PurchaseOrderCandidates,
        Self::FinanceOpenItems,
        Self::FinanceAllocationTrace,
        Self::FinanceInstructionStatus,
        Self::FinanceSettlementEvidence,
        Self::FinanceDifferences,
        Self::PsiMemberScope,
        Self::FinanceMemberScope,
        Self::AccountSelfStatus,
        Self::AccountSubjectStatus,
        Self::PaymentOperationStatus,
        Self::PaymentRefundSummary,
        Self::PaymentStatementDifferences,
    ];

    fn spec(
        self,
    ) -> (
        &'static str,
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    ) {
        match self {
            Self::PsiSelfOrganization => ("psi_self_organization", "psi.inventory.read", &[], &[]),
            Self::FinanceSelfOrganization => {
                ("finance_self_organization", "finance.items.read", &[], &[])
            }
            Self::InventoryPeriodSummary => (
                "inventory_period_summary",
                "psi.inventory.read",
                &["start", "end", "timezone"],
                &["warehouse_ids", "sku_ids", "group_by"],
            ),
            Self::InventoryEvidencePage => (
                "inventory_evidence_page",
                "psi.inventory.read",
                &["evidence_ref"],
                &["limit", "cursor", "row_kind"],
            ),
            Self::InventoryLossRanking => (
                "inventory_loss_ranking",
                "psi.inventory.read",
                &["evidence_ref", "rank_by"],
                &["limit"],
            ),
            Self::InventoryCatalogueMatch => (
                "inventory_catalogue_match",
                "psi.inventory.read",
                &["kind", "query"],
                &[],
            ),
            Self::LotTrace => (
                "lot_trace",
                "psi.lot.read",
                &["lot_id"],
                &["warehouse_ids", "limit", "cursor", "recall_only"],
            ),
            Self::OrderFulfillment => (
                "order_fulfillment",
                "psi.order.read",
                &["order_kind", "order_id"],
                &["as_of", "include_sales_documents"],
            ),
            Self::PurchaseOrderCandidates => (
                "purchase_order_candidates",
                "psi.order.read",
                &[],
                &["doc_no"],
            ),
            Self::FinanceOpenItems => (
                "finance_open_items",
                "finance.items.read",
                &["book"],
                &[
                    "partner_id",
                    "posting_id",
                    "as_of",
                    "currency",
                    "direction",
                    "outstanding",
                    "aggregate",
                    "limit",
                    "cursor",
                ],
            ),
            Self::FinanceAllocationTrace => (
                "finance_allocation_trace",
                "finance.allocations.read",
                &["item_id"],
                &["as_of", "limit", "cursor"],
            ),
            Self::FinanceInstructionStatus => (
                "finance_instruction_status",
                "finance.instructions.read",
                &["instruction_id"],
                &["include_refund_balance"],
            ),
            Self::FinanceSettlementEvidence => (
                "finance_settlement_evidence",
                "finance.allocations.read",
                &["settlement_id"],
                &["as_of"],
            ),
            Self::FinanceDifferences => (
                "finance_differences",
                "finance.differences.read",
                &[],
                &["statement_date", "limit", "cursor"],
            ),
            Self::PsiMemberScope => (
                "psi_member_scope",
                "psi.member.read",
                &["member_id"],
                &["include_target_ref"],
            ),
            Self::FinanceMemberScope => (
                "finance_member_scope",
                "finance.member.read",
                &["member_id"],
                &["include_target_ref"],
            ),
            Self::AccountSelfStatus => ("account_self_status", "account.self.read", &[], &[]),
            Self::AccountSubjectStatus => (
                "account_subject_status",
                "account.directory.read",
                &["target_ref"],
                &[],
            ),
            Self::PaymentOperationStatus => (
                "payment_operation_status",
                "payment.operations.read",
                &["instruction_id"],
                &[],
            ),
            Self::PaymentRefundSummary => (
                "payment_refund_summary",
                "payment.refunds.read",
                &["payment_id"],
                &["limit", "cursor"],
            ),
            Self::PaymentStatementDifferences => (
                "payment_statement_differences",
                "payment.differences.read",
                &[
                    "merchant_ref",
                    "statement_date",
                    "report_kind",
                    "report_scope",
                ],
                &["revision_id", "cursor"],
            ),
        }
    }

    pub fn name(self) -> &'static str {
        self.spec().0
    }
    pub fn scope(self) -> &'static str {
        self.spec().1
    }
    pub fn delegated_scopes(self, available: &[String]) -> Option<Vec<String>> {
        let has = |scope: &str| available.iter().any(|item| item == scope);
        if !has(self.scope())
            || (self == Self::PaymentRefundSummary && !has("payment.operations.read"))
        {
            return None;
        }
        let mut selected = vec![self.scope().to_owned()];
        if self == Self::PaymentRefundSummary {
            selected.push("payment.operations.read".into());
        }
        if self == Self::PaymentOperationStatus && has("payment.refunds.read") {
            selected.push("payment.refunds.read".into());
        }
        Some(selected)
    }

    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    fn route(self) -> (&'static str, &'static str) {
        match self {
            Self::PsiSelfOrganization
            | Self::InventoryPeriodSummary
            | Self::InventoryEvidencePage
            | Self::InventoryLossRanking
            | Self::InventoryCatalogueMatch
            | Self::LotTrace
            | Self::OrderFulfillment
            | Self::PurchaseOrderCandidates
            | Self::PsiMemberScope => ("psi-mcp", "psi-server"),
            Self::FinanceSelfOrganization
            | Self::FinanceOpenItems
            | Self::FinanceAllocationTrace
            | Self::FinanceInstructionStatus
            | Self::FinanceSettlementEvidence
            | Self::FinanceDifferences
            | Self::FinanceMemberScope => ("finance-mcp", "finance-server"),
            Self::AccountSelfStatus | Self::AccountSubjectStatus => {
                ("account-mcp", "account-server")
            }
            Self::PaymentOperationStatus
            | Self::PaymentRefundSummary
            | Self::PaymentStatementDifferences => ("payment-mcp", "payment-server"),
        }
    }
    pub fn audience(self) -> &'static str {
        self.route().0
    }
    pub fn source(self) -> &'static str {
        self.route().1
    }
    pub fn schema(self) -> Value {
        let (name, _, required, optional) = self.spec();
        let props: Map<String, Value> = required
            .iter()
            .chain(optional.iter())
            .map(|&field| (field.into(), Argument::for_field(field).schema()))
            .collect();
        let mut schema = json!({"type":"object","properties":props,"required":required,"additionalProperties":false});
        if self == Self::FinanceOpenItems {
            schema["if"] = json!({"required":["aggregate"]});
            schema["then"] = json!({"required":["direction"],"not":{"anyOf":[{"required":["cursor"]},{"required":["limit"]}]}});
        }
        json!({"name":name,"inputSchema":schema})
    }
    pub fn validate(self, args: &Value) -> Result<(), Error> {
        let (_, _, required, optional) = self.spec();
        let obj = args.as_object().ok_or(Error::Invalid)?;
        if !required.iter().all(|key| obj.contains_key(*key))
            || !obj.iter().all(|(key, value)| {
                (required.contains(&key.as_str()) || optional.contains(&key.as_str()))
                    && Argument::for_field(key).accepts(value)
            })
        {
            return Err(Error::Invalid);
        }
        if self == Self::FinanceOpenItems
            && obj.contains_key("aggregate")
            && (!obj.contains_key("direction")
                || obj.contains_key("limit")
                || obj.contains_key("cursor"))
        {
            return Err(Error::Invalid);
        }
        if self == Self::InventoryPeriodSummary {
            let (start, end) = (
                timestamp(&args["start"]).unwrap(),
                timestamp(&args["end"]).unwrap(),
            );
            if start >= end || end - start > chrono::Duration::days(366) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    pub fn is_catalogue_lookup(self) -> bool {
        matches!(
            self,
            Self::InventoryCatalogueMatch | Self::PurchaseOrderCandidates
        )
    }

    pub fn has_finance_pages(self) -> bool {
        matches!(self, Self::FinanceOpenItems | Self::FinanceAllocationTrace)
    }
}

enum Argument {
    Choice(&'static [&'static str]),
    Id,
    Ids,
    Limit,
    Flag,
    Timestamp,
    Timezone,
    Date,
    Query,
    DocumentNumber,
    Reference,
    Text,
    Aggregate,
}

impl Argument {
    fn for_field(field: &str) -> Self {
        match field {
            "rank_by" => Self::Choice(&["cost", "quantity"]),
            "row_kind" => Self::Choice(&["net_loss"]),
            "group_by" => Self::Choice(&["warehouse"]),
            "kind" => Self::Choice(&["sku", "warehouse"]),
            "order_kind" => Self::Choice(&["purchase", "sales"]),
            "report_kind" => Self::Choice(&["trade", "fund_flow", "settlement"]),
            "currency" => Self::Choice(&["CNY"]),
            "book" => Self::Choice(&["customer", "supplier"]),
            "direction" => Self::Choice(&["debit", "credit"]),
            "evidence_ref" | "lot_id" | "order_id" | "partner_id" | "posting_id"
            | "instruction_id" | "item_id" | "member_id" | "payment_id" | "revision_id"
            | "settlement_id" => Self::Id,
            "warehouse_ids" | "sku_ids" => Self::Ids,
            "limit" => Self::Limit,
            "include_target_ref"
            | "include_refund_balance"
            | "include_sales_documents"
            | "recall_only"
            | "outstanding" => Self::Flag,
            "start" | "end" | "as_of" => Self::Timestamp,
            "timezone" => Self::Timezone,
            "statement_date" => Self::Date,
            "query" => Self::Query,
            "doc_no" => Self::DocumentNumber,
            "merchant_ref" | "report_scope" => Self::Reference,
            "aggregate" => Self::Aggregate,
            _ => Self::Text,
        }
    }

    fn schema(&self) -> Value {
        match self {
            Self::Choice(values) => json!({"type":"string","enum":values}),
            Self::Id => json!({"type":"string","format":"uuid"}),
            Self::Ids => {
                json!({"type":"array","minItems":1,"maxItems":MAX_IDS,"items":Self::Id.schema()})
            }
            Self::Limit => json!({"type":"integer","minimum":1,"maximum":MAX_PAGE}),
            Self::Flag => json!({"type":"boolean"}),
            Self::Timestamp => json!({"type":"string","format":"date-time"}),
            Self::Date => json!({"type":"string","format":"date"}),
            Self::Timezone => json!({"type":"string","minLength":1}),
            Self::Query | Self::DocumentNumber => {
                json!({"type":"string","minLength":1,"maxLength":100})
            }
            Self::Reference => json!({"type":"string","minLength":1,"maxLength":256}),
            Self::Text => json!({"type":"string","minLength":1,"maxLength":4096}),
            Self::Aggregate => json!({"type":"object","additionalProperties":false,
            "required":["operation","field"],"if":{"required":["include_record"]},"then":{"properties":{"operation":{"enum":["min","max"]}}},"properties":{
                "operation":{"enum":["sum","count","min","max"]},
                "field":{"enum":["original_minor","applied_minor","unapplied_minor"]},
                "include_record":{"type":"boolean"}
            }}),
        }
    }

    fn accepts(&self, value: &Value) -> bool {
        let uuid = |v: &Value| v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_some();
        match self {
            Self::Id => uuid(value),
            Self::Choice(choices) => value.as_str().is_some_and(|s| choices.contains(&s)),
            Self::Ids => value.as_array().is_some_and(|items| {
                (1..=MAX_IDS).contains(&items.len()) && items.iter().all(uuid)
            }),
            Self::Limit => value.as_u64().is_some_and(|n| (1..=MAX_PAGE).contains(&n)),
            Self::Flag => value.is_boolean(),
            Self::Timestamp => timestamp(value).is_some(),
            Self::Timezone => value.as_str().is_some_and(|s| s.parse::<Tz>().is_ok()),
            Self::Query => value
                .as_str()
                .is_some_and(|s| (1..=100).contains(&s.chars().count())),
            Self::DocumentNumber => value.as_str().is_some_and(|s| {
                (1..=100).contains(&s.chars().count())
                    && s.trim() == s
                    && !s.chars().any(char::is_control)
            }),
            Self::Date => value.as_str().is_some_and(|day| {
                day.len() == 10 && chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok()
            }),
            Self::Reference => value
                .as_str()
                .is_some_and(|s| (1..=256).contains(&s.len()) && !s.chars().any(char::is_control)),
            Self::Aggregate => value.as_object().is_some_and(|aggregate| {
                (aggregate.len() == 2
                    || (aggregate.len() == 3
                        && value["include_record"].is_boolean()
                        && matches!(value["operation"].as_str(), Some("min" | "max"))))
                    && matches!(
                        value["operation"].as_str(),
                        Some("sum" | "count" | "min" | "max")
                    )
                    && matches!(
                        value["field"].as_str(),
                        Some("original_minor" | "applied_minor" | "unapplied_minor")
                    )
            }),
            Self::Text => value
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 4096),
        }
    }
}

pub fn known_scope(scope: &str) -> bool {
    Tool::ALL.iter().any(|tool| tool.scope() == scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(field: &str, schema: &Value) -> Value {
        if let Some(first) = schema["enum"].as_array().and_then(|values| values.first()) {
            return first.clone();
        }
        match (schema["type"].as_str(), schema["format"].as_str()) {
            (_, Some("uuid")) => json!(Uuid::nil()),
            (_, Some("date-time")) if field == "end" => json!("2026-02-02T00:00:00Z"),
            (_, Some("date-time")) => json!("2026-02-01T00:00:00Z"),
            (_, Some("date")) => json!("2026-02-01"),
            (Some("array"), _) => json!([Uuid::nil()]),
            (Some("integer"), _) => schema["minimum"].clone(),
            (Some("boolean"), _) => json!(false),
            (Some("object"), _) => json!({"operation":"sum","field":"original_minor"}),
            _ if field == "timezone" => json!("Asia/Shanghai"),
            _ => json!("example"),
        }
    }

    #[test]
    fn every_advertised_tool_accepts_its_fields_and_rejects_invalid_types() {
        for tool in Tool::ALL {
            let schema = &tool.schema()["inputSchema"];
            let fields = schema["properties"].as_object().unwrap();
            let mut args = json!({});
            for field in schema["required"].as_array().unwrap() {
                let name = field.as_str().unwrap();
                args[name] = example(name, &fields[name]);
            }
            assert!(tool.validate(&args).is_ok(), "{}", tool.name());
            for field in schema["required"].as_array().unwrap() {
                let mut missing = args.clone();
                missing
                    .as_object_mut()
                    .unwrap()
                    .remove(field.as_str().unwrap());
                assert!(tool.validate(&missing).is_err());
            }
            for (name, spec) in fields {
                let mut candidate = args.clone();
                candidate[name] = example(name, spec);
                if name == "aggregate" {
                    candidate["direction"] = json!("debit");
                }
                assert!(tool.validate(&candidate).is_ok(), "{} {name}", tool.name());
                candidate[name] = Value::Null;
                assert!(tool.validate(&candidate).is_err(), "{} {name}", tool.name());
            }
        }
    }
}
