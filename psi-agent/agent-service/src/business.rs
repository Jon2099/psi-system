pub(crate) mod analysis;
pub mod conditions;
pub mod execution;
pub(crate) mod explanation;

use crate::api::Error;
use chrono::{DateTime, Utc, Weekday};
use chrono_tz::Tz;
use conditions::{Condition, ConditionSources, Source};
use psi_agent_framework::time::{
    AccountingPeriod, Resolution, Window, compare, resolve, resolve_cutoff,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
use uuid::Uuid;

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
        let props: Map<String, Value> = required.iter().chain(optional.iter()).map(|&field| {
            if let Some(choices) = argument_choices(field) {
                return (field.into(), json!({"type":"string","enum":choices}));
            }
            if uuid_argument(field) {
                return (field.into(), json!({"type":"string","format":"uuid"}));
            }
            (field.into(), match field {
                "warehouse_ids" | "sku_ids" => json!({"type":"array","minItems":1,"maxItems":200,"items":{"type":"string","format":"uuid"}}),
                "limit" => json!({"type":"integer","minimum":1,"maximum":200}),
                "include_target_ref" | "include_refund_balance" | "include_sales_documents" | "recall_only" | "outstanding" => json!({"type":"boolean"}),
                "doc_no" | "query" => json!({"type":"string","minLength":1,"maxLength":100}),
                "start" | "end" | "as_of" => json!({"type":"string","format":"date-time"}),
                "statement_date" => json!({"type":"string","format":"date"}),
                "aggregate" => json!({"type":"object","additionalProperties":false,
                    "required":["operation","field"],"properties":{
                        "operation":{"enum":["sum","count","min","max"]},
                        "field":{"enum":["original_minor","applied_minor","unapplied_minor"]},
                        "include_record":{"type":"boolean"}
                    }}),
                _ => json!({"type":"string","minLength":1,"maxLength":4096}),
            })
        }).collect();
        json!({"name":name,"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false}})
    }
    pub fn validate(self, args: &Value) -> Result<(), Error> {
        let (_, _, required, optional) = self.spec();
        let obj = args.as_object().ok_or(Error::Invalid)?;
        let uuid = |v: &Value| v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_some();
        if !required.iter().all(|key| obj.contains_key(*key))
            || !obj.iter().all(|(key, value)| {
                let key = key.as_str();
                if !required.contains(&key) && !optional.contains(&key) {
                    return false;
                }
                if let Some(allowed) = argument_choices(key) {
                    return value.as_str().is_some_and(|val| allowed.contains(&val));
                }
                match key {
                    "warehouse_ids" | "sku_ids" => value.as_array().is_some_and(|items| {
                        (1..=200).contains(&items.len()) && items.iter().all(uuid)
                    }),
                    "limit" => value.as_u64().is_some_and(|n| (1..=200).contains(&n)),
                    "include_target_ref"
                    | "include_refund_balance"
                    | "include_sales_documents"
                    | "recall_only"
                    | "outstanding" => value.is_boolean(),
                    "start" | "end" | "as_of" => timestamp(value).is_some(),
                    "timezone" => value.as_str().is_some_and(|s| s.parse::<Tz>().is_ok()),
                    "query" => value
                        .as_str()
                        .is_some_and(|s| (1..=100).contains(&s.chars().count())),
                    "doc_no" => value.as_str().is_some_and(|s| {
                        (1..=100).contains(&s.chars().count())
                            && s.trim() == s
                            && !s.chars().any(char::is_control)
                    }),
                    "statement_date" => value.as_str().is_some_and(|day| {
                        day.len() == 10
                            && chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok()
                    }),
                    "merchant_ref" | "report_scope" => value.as_str().is_some_and(|s| {
                        (1..=256).contains(&s.len()) && !s.chars().any(char::is_control)
                    }),
                    "aggregate" => value.as_object().is_some_and(|aggregate| {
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
                    _ if uuid_argument(key) => uuid(value),
                    _ => value
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 4096),
                }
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
            if start >= end || (end - start).num_days() > 366 {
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

fn argument_choices(field: &str) -> Option<&'static [&'static str]> {
    Some(match field {
        "rank_by" => &["cost", "quantity"],
        "row_kind" => &["net_loss"],
        "group_by" => &["warehouse"],
        "kind" => &["sku", "warehouse"],
        "order_kind" => &["purchase", "sales"],
        "report_kind" => &["trade", "fund_flow", "settlement"],
        "book" => &["customer", "supplier"],
        "direction" => &["debit", "credit"],
        _ => return None,
    })
}

fn uuid_argument(field: &str) -> bool {
    matches!(
        field,
        "evidence_ref"
            | "lot_id"
            | "order_id"
            | "partner_id"
            | "posting_id"
            | "instruction_id"
            | "item_id"
            | "member_id"
            | "payment_id"
            | "revision_id"
            | "settlement_id"
    )
}

pub fn known_scope(scope: &str) -> bool {
    Tool::ALL.iter().any(|tool| tool.scope() == scope)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub text: String,
    pub timezone: Option<Tz>,
    #[serde(default)]
    pub context: Filters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_run_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from_run_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_new_task: bool,
}

pub fn new_task_question(text: &str) -> Option<&str> {
    let text = text.trim();
    let body = text.strip_prefix('请').unwrap_or(text).trim_start();
    if let Some(question) = body.strip_prefix("另查") {
        return Some(question.trim_start_matches(task_delimiter));
    }
    ["换个问题", "另起查询", "新问题"]
        .into_iter()
        .find_map(|prefix| {
            let question = body.strip_prefix(prefix)?;
            (question.is_empty() || question.starts_with(task_delimiter))
                .then(|| question.trim_start_matches(task_delimiter))
        })
}

fn task_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '。' | '，' | ',' | '：' | ':')
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filters {
    pub warehouse_ids: Vec<Uuid>,
    pub sku_ids: Vec<Uuid>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clear_warehouse_filter: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clear_sku_filter: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_grouping: Option<InventoryGrouping>,
    pub reference: Option<Reference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_statement: Option<PaymentStatement>,
}

impl Filters {
    pub fn clears_scope(&self) -> bool {
        self.clear_warehouse_filter || self.clear_sku_filter
    }

    pub(crate) fn inherit(&mut self, prior: &Self) {
        if self.warehouse_ids.is_empty() && !self.clear_warehouse_filter {
            self.warehouse_ids.clone_from(&prior.warehouse_ids);
            self.clear_warehouse_filter = prior.clear_warehouse_filter;
        }
        if self.sku_ids.is_empty() && !self.clear_sku_filter {
            self.sku_ids.clone_from(&prior.sku_ids);
            self.clear_sku_filter = prior.clear_sku_filter;
        }
        if self.reference.is_none() {
            self.reference = prior.reference.clone();
        }
        if self.inventory_grouping.is_none() {
            self.inventory_grouping = prior.inventory_grouping;
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryGrouping {
    Warehouse,
    Total,
}

/// The caller stores the verbatim message. Only complete, unquoted clauses edit the scope.
pub fn inventory_scope_input(input: &Input, grouping_enabled: bool) -> Input {
    let mut incoming = input.clone();
    let mut clauses = Vec::new();
    let mut delimiters = Vec::new();
    let mut start = 0;
    for (index, ch) in input.text.char_indices() {
        if delimiters.last() == Some(&ch) {
            delimiters.pop();
        } else if let Some(close) = match ch {
            '「' => Some('」'),
            '『' => Some('』'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '"' => Some('"'),
            _ => None,
        } {
            delimiters.push(close);
        } else if delimiters.is_empty()
            && matches!(ch, '，' | ',' | '。' | '；' | ';' | '！' | '!' | '？' | '?')
        {
            clauses.push(&input.text[start..index + ch.len_utf8()]);
            start = index + ch.len_utf8();
        }
    }
    clauses.push(&input.text[start..]);
    let mut removed = false;
    incoming.text = clauses
        .into_iter()
        .filter(|clause| {
            let text = clause
                .trim()
                .trim_end_matches(['，', ',', '。', '；', ';', '！', '!', '？', '?'])
                .trim();
            match text.strip_prefix('请').unwrap_or(text) {
                "取消仓库筛选" | "清除仓库筛选" | "全部可见仓库" => {
                    incoming.context.clear_warehouse_filter = true
                }
                "取消商品筛选" | "清除商品筛选" | "全部商品" => {
                    incoming.context.clear_sku_filter = true
                }
                "按仓库拆开" | "按仓库拆开看看" | "再按仓库拆开看看" | "按仓库分组" | "分仓看"
                    if grouping_enabled =>
                {
                    incoming
                        .context
                        .inventory_grouping
                        .get_or_insert(InventoryGrouping::Warehouse);
                }
                "合计查看" | "看合计" if grouping_enabled => {
                    incoming
                        .context
                        .inventory_grouping
                        .get_or_insert(InventoryGrouping::Total);
                }
                _ => return true,
            }
            removed = true;
            false
        })
        .collect::<String>();
    if removed && incoming.text.trim().is_empty() {
        incoming.text = "继续".into();
    }
    incoming
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentStatement {
    pub merchant_ref: String,
    pub statement_date: chrono::NaiveDate,
    pub report_kind: String,
    pub report_scope: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    PurchaseOrder,
    SalesOrder,
    Lot,
    Instruction,
    ChannelPayment,
    Posting,
    OpenItem,
    Partner,
    PsiMember,
    FinanceMember,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub kind: ReferenceKind,
    pub id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Call {
    pub tool: Tool,
    pub args: Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Inventory,
    Loss,
    InventoryAndLoss,
    Lot,
    RecallReason,
    Purchase,
    Sales,
    Payables,
    Receivables,
    Allocation,
    Funds,
    Account,
    Member,
    Differences,
}

impl Intent {
    pub fn inventory(self) -> bool {
        matches!(self, Self::Inventory | Self::Loss | Self::InventoryAndLoss)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Plan {
    pub intent: Option<Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) analysis: Option<analysis::Analysis>,
    pub window: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Window>,
    #[serde(default)]
    pending_comparison_shift: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accounting_choices: Option<AccountingChoices>,
    pub filters: Filters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on_run_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "ConditionSources::is_empty")]
    pub condition_sources: ConditionSources,
    #[serde(skip)]
    pub uses_previous: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_offers: Vec<crate::recall::Offered>,
    pub calls: Vec<Call>,
    #[serde(default)]
    pub lookup: Option<Call>,
    #[serde(default)]
    pub rank_by: Option<String>,
    pub clarification: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choose_warehouse: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_inventory_metric: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_confirmation: Option<CatalogueConfirmation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_pair: Option<CataloguePair>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_details: Option<LossDetails>,
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LossDetails {
    Choose {
        source: Uuid,
        choices: Vec<LossPeriod>,
    },
    Read(Box<Evidence>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LossPeriod {
    pub snapshot: Uuid,
    pub role: PeriodRole,
    pub choice: TimeChoice,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogueConfirmation {
    Selected(Candidate),
    SelectAgain,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogueKind {
    Warehouse,
    Product,
}

impl CatalogueKind {
    fn key(self) -> &'static str {
        match self {
            Self::Warehouse => "warehouse",
            Self::Product => "sku",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CatalogueTarget {
    pub call: Call,
    pub confirmation: Option<CatalogueConfirmation>,
}

impl CatalogueTarget {
    fn new(kind: &str, name: &str) -> Self {
        Self {
            call: Call {
                tool: Tool::InventoryCatalogueMatch,
                args: json!({"kind":kind,"query":name}),
            },
            confirmation: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CataloguePair {
    pub warehouse: CatalogueTarget,
    pub product: CatalogueTarget,
    pub asking: Option<CatalogueKind>,
}

impl Plan {
    pub(crate) fn continuation_summary(&self) -> Value {
        let finance = self
            .calls
            .iter()
            .find(|call| call.tool == Tool::FinanceOpenItems);
        json!({
            "intent": self.intent,
            "analysis": self.analysis,
            "has_cutoff_or_window": self.window.is_some(),
            "has_reference": self.filters.reference.is_some(),
            "has_warehouse_filter": !self.filters.warehouse_ids.is_empty(),
            "has_sku_filter": !self.filters.sku_ids.is_empty(),
            "outstanding_only": finance.map(|call| call.args["outstanding"] == true),
        })
    }

    pub fn filter_outstanding(&mut self, text: &str, prior: Option<&Self>) {
        let inherits = self.uses_previous
            && prior.is_some_and(|prior| {
                prior.intent == self.intent
                    && prior.calls.iter().any(|call| {
                        call.tool == Tool::FinanceOpenItems && call.args["outstanding"] == true
                    })
            });
        let outstanding = finance_status_change(text).unwrap_or(inherits);
        if outstanding {
            for call in self
                .calls
                .iter_mut()
                .filter(|call| call.tool == Tool::FinanceOpenItems)
            {
                call.args["outstanding"] = json!(true);
            }
        }
    }

    pub(crate) fn require_supported_followup(&mut self, text: &str, unsupported: bool) {
        let finance = matches!(self.intent, Some(Intent::Receivables | Intent::Payables));
        let unknown_finance_filter = finance
            && ([
                "超过",
                "大于",
                "小于",
                "不少于",
                "不超过",
                "逾期",
                "币种",
                "排除",
                "不含",
                "只看已核销",
            ]
            .iter()
            .any(|term| text.contains(term))
                || (text.contains("只看") || text.contains("仅看"))
                    && finance_status_change(text).is_none()
                    && self.condition_sources.get(&Condition::Reference) != Some(&Source::Message)
                    && self.condition_sources.get(&Condition::Window) != Some(&Source::Message));
        if unsupported || unknown_finance_filter {
            self.clarification("当前查询无法应用这项筛选，请明确要变更的条件。");
            self.calls.clear();
            self.lookup = None;
        }
    }

    pub(crate) fn empty(intent: Option<Intent>, filters: Filters) -> Self {
        Self {
            intent,
            analysis: None,
            window: None,
            comparison: None,
            pending_comparison_shift: false,
            accounting_choices: None,
            filters,
            based_on_run_id: None,
            task_id: None,
            condition_sources: ConditionSources::new(),
            uses_previous: false,
            history_offers: vec![],
            calls: vec![],
            lookup: None,
            rank_by: None,
            clarification: None,
            choose_warehouse: false,
            awaiting_inventory_metric: false,
            catalogue_confirmation: None,
            catalogue_pair: None,
            loss_details: None,
            missing: vec![],
        }
    }

    pub(crate) fn assistant_identity() -> Self {
        Self::query_guidance(
            "我是经营助手，能帮助您查询库存、采购与销售履约、财务往来和账号状态，并查看您有权限访问的数据依据。",
        )
    }

    pub(crate) fn unclear_reference_question() -> Self {
        Self::query_guidance("请说明要核对这份单据的哪项业务信息，例如收货数量或付款状态。")
    }

    pub(crate) fn query_guidance(text: &str) -> Self {
        let mut plan = Self::empty(None, Filters::default());
        plan.clarification(text);
        plan
    }

    pub(crate) fn available_queries(
        tools: &[Tool],
        inventory_cost: Option<bool>,
        incomplete: bool,
    ) -> Self {
        let mut labels = Vec::new();
        for (tool, label) in [
            (Tool::InventoryPeriodSummary, "库存与报损数量（可见仓库）"),
            (Tool::LotTrace, "批次追溯"),
            (Tool::OrderFulfillment, "订单履约（按原单权限）"),
            (Tool::FinanceOpenItems, "应收与应付往来"),
            (Tool::FinanceAllocationTrace, "核销记录"),
            (Tool::FinanceInstructionStatus, "资金指令状态"),
            (Tool::FinanceDifferences, "财务对账差异"),
            (Tool::PsiMemberScope, "进销存成员权限"),
            (Tool::FinanceMemberScope, "财务成员权限"),
            (Tool::AccountSelfStatus, "本人账号状态"),
            (Tool::PaymentOperationStatus, "渠道执行状态"),
            (Tool::PaymentRefundSummary, "渠道退款进度"),
            (Tool::PaymentStatementDifferences, "渠道账单差异"),
        ] {
            if tools.contains(&tool) {
                labels.push(label);
            }
        }
        let mut text = if labels.is_empty() {
            "本次未核对到可用的经营查询。".into()
        } else {
            format!("按本轮核对的账号权限，您可以查询{}。", labels.join("、"))
        };
        if let Some(visible) =
            inventory_cost.filter(|_| tools.contains(&Tool::InventoryPeriodSummary))
        {
            text.push_str(if visible {
                "库存成本和报损金额可见。"
            } else {
                "库存成本和报损金额当前不可见。"
            });
        }
        if incomplete {
            text.push_str("部分业务服务暂时无法核对，以上仅列出已确认的范围。");
        }
        Self::query_guidance(&text)
    }

    pub(crate) fn result_dimensions(prior: Option<Intent>) -> Self {
        let text = match prior {
            Some(intent) if intent.inventory() => {
                "这份库存或报损结果可以按仓库拆开、筛选商品，或对比统计期。您想按哪种方式继续？"
            }
            Some(Intent::Purchase | Intent::Sales) => {
                "这份订单结果可以继续核对已履约、待履约和退回数量。您想查看哪一项？"
            }
            Some(Intent::Payables | Intent::Receivables) => {
                "这份往来结果可以按往来对象、历史截止时间或未核销状态查看。您想查看哪一项？"
            }
            Some(_) => "请指明这份结果中想进一步查看的项目或范围。",
            None => "请先指定一份结果，例如刚才的库存报告，再问可以怎样查看。",
        };
        Self::query_guidance(text)
    }

    pub fn history_clarification(filters: Filters, offers: Vec<crate::recall::Offered>) -> Self {
        let mut plan = Self::empty(None, filters);
        plan.clarification(if offers.is_empty() {
            "没有找到当前可选的库存或报损查询，请指定轮次或重新描述查询条件。"
        } else {
            "请选择要沿用的历史查询。"
        });
        plan.history_offers = offers;
        plan
    }

    pub fn bind_task(&mut self, run_id: Uuid, base: Option<(Uuid, &Plan)>) {
        let version = psi_agent_framework::task::Version::bind(
            run_id,
            base.map(|(id, plan)| (id, plan.task_id)),
        );
        self.task_id = Some(version.task_id);
        self.based_on_run_id = version.based_on_run_id;
        if let Some(base) = self.based_on_run_id {
            for source in self.condition_sources.values_mut() {
                source.attach_base(base);
            }
        }
    }

    pub fn loss_details(
        input: &Input,
        request: LossDetailRequest,
        source: Option<Uuid>,
        filters: Filters,
        mut reports: Vec<Evidence>,
    ) -> Self {
        let changed = [
            (&input.context.warehouse_ids, &filters.warehouse_ids),
            (&input.context.sku_ids, &filters.sku_ids),
        ]
        .into_iter()
        .any(|(requested, previous)| {
            !requested.is_empty()
                && (requested.iter().any(|id| !previous.contains(id))
                    || previous.iter().any(|id| !requested.contains(id)))
        });
        let mut plan = Self::empty(None, filters);
        if changed
            || input.timezone.is_some()
            || input.context.clears_scope()
            || input.context.inventory_grouping.is_some()
            || input.context.reference.is_some()
            || input.context.payment_statement.is_some()
        {
            plan.clarification("请先按新的查询条件生成报损报告，再查看报损单。");
            return plan;
        }
        reports.retain(|report| request.includes(report));
        if reports.len() == 1 {
            let mut report = reports.pop().expect("one selected report");
            plan.intent = Some(Intent::Loss);
            plan.window = report.window.clone();
            plan.mark(Condition::Intent, Source::Message);
            for condition in [
                Condition::Window,
                Condition::Warehouse,
                Condition::Product,
                Condition::Grouping,
            ] {
                plan.mark(condition, Source::Inherited { run_id: source });
            }
            report.call = Call {
                tool: Tool::InventoryEvidencePage,
                args: json!({"evidence_ref":report.snapshot,"row_kind":"net_loss","limit":1}),
            };
            plan.calls.push(report.call.clone());
            plan.loss_details = Some(LossDetails::Read(Box::new(report)));
        } else if let Some(source) = source.filter(|_| reports.len() > 1) {
            let choices: Vec<_> = reports
                .into_iter()
                .filter_map(|report| {
                    let role = report.period_role?;
                    Some(LossPeriod {
                        snapshot: report.snapshot?,
                        role,
                        choice: TimeChoice {
                            label: format!("看{}报损单", role.label()),
                            window: report.window?,
                        },
                    })
                })
                .collect();
            if choices.len() > 1 {
                plan.clarification("请选择要查看哪个统计期的报损单。");
                plan.loss_details = Some(LossDetails::Choose { source, choices });
            } else {
                plan.clarification("请先查询一个明确统计期的报损报告。");
            }
        } else {
            plan.clarification("请先查询对应统计期的库存或报损报告，再查看报损单。");
        }
        plan
    }

    fn clarification(&mut self, text: &str) {
        self.clarification = Some(text.into());
    }

    pub fn require_warehouse_choice(&mut self) {
        self.clarification("原查询的仓库当前不可用，请选择有权限的仓库继续。");
        self.filters.warehouse_ids.clear();
        self.filters.clear_warehouse_filter = false;
        self.condition_sources.remove(&Condition::Warehouse);
        self.calls.clear();
        self.choose_warehouse = true;
    }
    fn call(&mut self, tool: Tool, args: Value) {
        self.calls.push(Call { tool, args });
    }

    pub fn apply_catalogue_choice(&mut self, input: &Input, choice: Filters) {
        if self
            .lookup
            .as_ref()
            .is_some_and(|call| call.tool == Tool::PurchaseOrderCandidates)
        {
            self.lookup = None;
            self.catalogue_confirmation = None;
            if let Some(reference) = choice
                .reference
                .filter(|item| item.kind == ReferenceKind::PurchaseOrder)
            {
                self.purchase_order_call(reference.id);
                self.filters.reference = Some(reference);
            } else {
                self.clarification("请重新选择要核对的采购单。");
            }
            return;
        }
        let mut input = input.clone();
        if !choice.sku_ids.is_empty() {
            self.filters.sku_ids = choice.sku_ids.clone();
            self.filters.clear_sku_filter = false;
            input.context.sku_ids = choice.sku_ids;
        }
        if !choice.warehouse_ids.is_empty() {
            self.filters.warehouse_ids = choice.warehouse_ids.clone();
            self.filters.clear_warehouse_filter = false;
            input.context.warehouse_ids = choice.warehouse_ids;
        }
        self.lookup = None;
        if self.catalogue_confirmation.take().is_some() {
            self.build_inventory_calls();
            return;
        }
        self.bind_inventory(&input, false);
        if self.lookup.take().is_some() {
            self.clarification("请在查询条件里选定剩余的仓库或商品范围。");
        }
    }

    pub fn apply_catalogue_pair(&mut self, warehouse: Candidate, product: Candidate) {
        self.filters.warehouse_ids = warehouse.context.warehouse_ids;
        self.filters.sku_ids = product.context.sku_ids;
        self.filters.clear_warehouse_filter = false;
        self.filters.clear_sku_filter = false;
        self.catalogue_pair = None;
        self.build_inventory_calls();
    }

    pub fn require_single_named_filter(&mut self) {
        self.catalogue_pair = None;
        self.awaiting_inventory_metric = false;
        self.clarification("请先在查询条件里选定仓库或商品，再继续这项查询。");
    }

    fn catalogue_target(&self, kind: CatalogueKind) -> Option<CatalogueTarget> {
        if let Some(pair) = &self.catalogue_pair {
            return Some(match kind {
                CatalogueKind::Warehouse => pair.warehouse.clone(),
                CatalogueKind::Product => pair.product.clone(),
            });
        }
        let call = self
            .lookup
            .as_ref()
            .filter(|call| call.args["kind"] == kind.key())?;
        Some(CatalogueTarget {
            call: call.clone(),
            confirmation: self.catalogue_confirmation.clone(),
        })
    }

    fn inherit_unresolved_catalogue(&mut self, previous: &Self) {
        if self.catalogue_pair.is_some()
            || self.clarification.is_some()
            || !self.missing.is_empty()
            || previous.awaiting_inventory_metric
            || (previous.lookup.is_none() && previous.catalogue_pair.is_none())
        {
            return;
        }
        self.inherit_catalogue_targets(previous);
    }

    fn inherit_catalogue_targets(&mut self, previous: &Self) {
        let pending = |kind| {
            self.catalogue_target(kind)
                .or_else(|| previous.catalogue_target(kind))
        };
        let warehouse = (self.filters.warehouse_ids.is_empty()
            && !self.filters.clear_warehouse_filter)
            .then(|| pending(CatalogueKind::Warehouse))
            .flatten();
        let product = (self.filters.sku_ids.is_empty() && !self.filters.clear_sku_filter)
            .then(|| pending(CatalogueKind::Product))
            .flatten();
        if warehouse.is_some() && self.catalogue_target(CatalogueKind::Warehouse).is_none() {
            self.mark(Condition::Warehouse, Source::inherited());
        }
        if product.is_some() && self.catalogue_target(CatalogueKind::Product).is_none() {
            self.mark(Condition::Product, Source::inherited());
        }
        match (warehouse, product) {
            (Some(warehouse), Some(product)) => {
                self.catalogue_pair = Some(CataloguePair {
                    warehouse,
                    product,
                    asking: None,
                });
                self.lookup = None;
                self.catalogue_confirmation = None;
            }
            (Some(target), None) | (None, Some(target)) => {
                self.lookup = Some(target.call);
                self.catalogue_confirmation = target.confirmation;
            }
            (None, None) => return,
        }
        self.calls.clear();
    }

    pub fn resume_catalogue(&self, input: &Input, candidates: &[Candidate]) -> Option<Self> {
        if input.context.clears_scope()
            || self.awaiting_inventory_metric
            || self.lookup.is_none()
                && self
                    .catalogue_pair
                    .as_ref()
                    .and_then(|pair| pair.asking)
                    .is_none()
        {
            return None;
        }
        let text = input.text.trim();
        let purchase = self
            .lookup
            .as_ref()
            .is_some_and(|call| call.tool == Tool::PurchaseOrderCandidates);
        let clicked = text == "按已选范围继续";
        let reply = catalogue_reply_text(text);
        let mut matching = candidates.iter().filter(|candidate| {
            if purchase {
                candidate.matches_reply(&reply)
                    && input
                        .context
                        .reference
                        .as_ref()
                        .is_none_or(|_| candidate.matches_context(&input.context))
            } else if clicked {
                candidate.matches_context(&input.context)
            } else {
                candidate.matches_reply(&reply)
            }
        });
        let first = matching.next();
        let typed_purchase = if purchase && first.is_none() && input.context.reference.is_none() {
            purchase_reply_code(text)
        } else {
            None
        };
        let replying = clicked
            || first.is_some()
            || typed_purchase.is_some()
            || (purchase && input.reply_to_run_id.is_some())
            || (classify(text).is_none()
                && input.context.reference.is_none()
                && !inventory_topic(text)
                && (matches!(reply.as_str(), "对" | "是" | "是的")
                    || SPECIFICATION_REPLY.is_match(&reply)));
        if !replying {
            return None;
        }
        let mut next = self.clone();
        next.mark_inherited_conditions();
        if !purchase && input.context.inventory_grouping.is_some() {
            next.filters.inventory_grouping = input.context.inventory_grouping;
            next.mark(Condition::Grouping, Source::Message);
        }
        next.calls.clear();
        next.clarification = None;
        if purchase
            && (!input.context.warehouse_ids.is_empty() || !input.context.sku_ids.is_empty())
        {
            next.clarification("请移除仓库和商品筛选，再核对整张采购单的款项。");
            return Some(next);
        }
        if let Some(doc_no) = typed_purchase {
            next.lookup = Some(Call {
                tool: Tool::PurchaseOrderCandidates,
                args: json!({"doc_no":doc_no}),
            });
            next.catalogue_confirmation = None;
            next.mark(Condition::Reference, Source::Message);
            return Some(next);
        }
        let confirmation = Some(match first.filter(|_| matching.next().is_none()) {
            Some(candidate) => CatalogueConfirmation::Selected(candidate.clone()),
            None => CatalogueConfirmation::SelectAgain,
        });
        if matches!(&confirmation, Some(CatalogueConfirmation::Selected(_))) {
            let kind = next.catalogue_pair.as_ref().and_then(|pair| pair.asking);
            let field = match (purchase, kind) {
                (true, _) => Condition::Reference,
                (_, Some(CatalogueKind::Warehouse)) => Condition::Warehouse,
                (_, Some(CatalogueKind::Product)) => Condition::Product,
                _ if next
                    .lookup
                    .as_ref()
                    .is_some_and(|call| call.args["kind"] == "warehouse") =>
                {
                    Condition::Warehouse
                }
                _ => Condition::Product,
            };
            next.mark(field, Source::Message);
        }
        if let Some(pair) = &mut next.catalogue_pair {
            match pair.asking? {
                CatalogueKind::Warehouse => pair.warehouse.confirmation = confirmation,
                CatalogueKind::Product => pair.product.confirmation = confirmation,
            }
        } else {
            next.catalogue_confirmation = confirmation;
        }
        Some(next)
    }

    pub fn offer_purchase_candidates(&mut self, input: &Input, calendar: Calendar) {
        let text = input.text.trim();
        let new_order = self.intent == Some(Intent::Purchase)
            && input.start_new_task
            && self.calls.is_empty()
            && (text.contains("采购订单") || text.contains("采购单"));
        let payment = self.intent == Some(Intent::Funds)
            && text.contains("采购")
            && [
                "付清",
                "结清",
                "实付",
                "付了",
                "付款状态",
                "付款进度",
                "已付款",
                "是否付款",
                "付过",
            ]
            .iter()
            .any(|word| text.contains(word))
            && !["可退", "退款", "原收款"]
                .iter()
                .any(|word| text.contains(word));
        if input.context.reference.is_some() || !(new_order || payment) {
            return;
        }
        let doc_no = PURCHASE_DOC_NO
            .captures(text)
            .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
            .map(|code| code.as_str().trim());
        if doc_no.is_none()
            && (!self.calls.is_empty()
                || self.filters.reference.is_some()
                || !input_ids(text).is_empty())
        {
            return;
        }
        self.calls.clear();
        self.clarification = None;
        self.filters.reference = None;
        if !input.context.warehouse_ids.is_empty() || !input.context.sku_ids.is_empty() {
            self.clarification("请移除仓库和商品筛选，再核对整张采购单。");
            return;
        }
        let time_text = PURCHASE_DOC_NO.replace(text, " ");
        if let Err(reason) = self.bind_purchase_cutoff(&time_text, calendar) {
            self.clarification(reason);
            return;
        }
        let tool = Tool::PurchaseOrderCandidates;
        let args = doc_no.map_or_else(|| json!({}), |no| json!({"doc_no":no}));
        if tool.validate(&args).is_err() {
            self.clarification("请提供有效的采购单号。");
        } else {
            if doc_no.is_some() {
                self.mark(Condition::Reference, Source::Message);
            }
            self.lookup = Some(Call { tool, args });
        }
    }

    fn bind_purchase_cutoff(&mut self, text: &str, calendar: Calendar) -> Result<(), &'static str> {
        self.window = match resolve_cutoff(
            text,
            calendar.received_at,
            calendar.timezone,
            calendar.week,
            calendar.turn,
            None,
        ) {
            Resolution::Resolved(window)
                if matches!(window.expression.as_str(), "当前" | "截至现在") =>
            {
                None
            }
            Resolution::Resolved(window) if window.end_exclusive <= calendar.received_at => {
                Some(calendar.pin(window))
            }
            Resolution::Absent if !text.contains("历史") && !text.contains("截至") => None,
            _ => return Err("请选择已结束的日期或明确的历史截止时刻。"),
        };
        if self.window.is_some() {
            self.mark(Condition::Window, Source::Message);
        }
        Ok(())
    }

    fn purchase_order_call(&mut self, id: Uuid) {
        let mut args = json!({"order_kind":"purchase","order_id":id});
        if let Some(window) = &self.window {
            args["as_of"] = json!(window.end_exclusive);
        }
        self.call(Tool::OrderFulfillment, args);
    }

    pub fn answers_clarification(&self, input: &Input, answer: &Answer) -> bool {
        let text = input.text.trim();
        (answer.metric_window.is_some() && continues_inventory_metric(text, Some(self)))
            || (answer.choose_warehouse && text == "按已选范围继续")
            || answer
                .time_choices
                .iter()
                .any(|choice| choice.label == text)
    }

    fn bind_inventory(&mut self, input: &Input, choosing: bool) {
        let input_text = input.text.trim();
        let explicit_warehouse =
            !input.context.warehouse_ids.is_empty() || input.context.clear_warehouse_filter;
        let explicit_sku = !input.context.sku_ids.is_empty() || input.context.clear_sku_filter;
        let question = NAMED_FILTER.replace_all(input_text, " ");
        let ids = input_ids(&question);
        let raw_id = (ids.len() == 1).then(|| *ids.first().unwrap());
        if question.contains("平均") || question.contains("损耗率") || question.contains("盘亏")
        {
            self.missing
                .push("该指标需要单独的源端统计口径，暂无法核实。".into());
            return;
        }
        let mut warehouse_name = None;
        let mut warehouse_clause = None;
        let mut sku_name = None;
        for matched in NAMED_FILTER.captures_iter(input_text) {
            let named_warehouse = matched.get(2).or_else(|| {
                matched
                    .get(0)
                    .filter(|value| value.as_str().starts_with("仓库"))
                    .and_then(|_| matched.get(1))
            });
            if named_warehouse.is_some() {
                warehouse_clause = matched.get(0);
            }
            let (selected, name) = match named_warehouse {
                Some(name) if !explicit_warehouse && raw_id.is_none() => {
                    (&mut warehouse_name, name)
                }
                None if !explicit_sku => (&mut sku_name, matched.get(1).unwrap()),
                _ => continue,
            };
            let name = name.as_str().trim();
            if name.is_empty() || selected.replace(name).is_some_and(|prior| prior != name) {
                self.clarification("请在查询条件里选定要查询的仓库和商品范围。");
                return;
            }
        }
        let spoken_text = warehouse_clause.map(|clause| {
            format!(
                "{} {}",
                &input_text[..clause.start()],
                &input_text[clause.end()..]
            )
        });
        if sku_name.is_none() && !explicit_sku {
            let pattern = if self.intent.is_some() {
                &*SPOKEN_INVENTORY
            } else {
                &*SPOKEN_TOPIC
            };
            sku_name = pattern
                .captures(spoken_text.as_deref().unwrap_or(input_text))
                .and_then(|matched| {
                    let scope = matched.name("scope")?.as_str();
                    product_name(
                        scope,
                        self.window
                            .as_ref()
                            .map(|window| window.expression.as_str()),
                    )
                });
        }
        if let (Some(warehouse), Some(product)) = (warehouse_name, sku_name) {
            self.filters.warehouse_ids.clear();
            self.filters.sku_ids.clear();
            self.filters.clear_warehouse_filter = false;
            self.filters.clear_sku_filter = false;
            self.mark(Condition::Warehouse, Source::Message);
            self.mark(Condition::Product, Source::Message);
            self.catalogue_pair = Some(CataloguePair {
                warehouse: CatalogueTarget::new("warehouse", warehouse),
                product: CatalogueTarget::new("sku", product),
                asking: None,
            });
            return;
        }
        if !explicit_warehouse && warehouse_name.is_none() && input_text.contains('仓') {
            if let Some(id) =
                raw_id.filter(|_| input_text.contains("只看") || input_text.contains("仓库"))
            {
                self.filters.warehouse_ids = vec![id];
                self.filters.clear_warehouse_filter = false;
                self.mark(Condition::Warehouse, Source::Message);
            } else {
                if choosing {
                    self.require_warehouse_choice();
                } else {
                    self.clarification("请在查询条件里选择要查看的仓库，或提供仓库 ID。");
                }
                return;
            }
        }
        if choosing
            && self.filters.warehouse_ids.is_empty()
            && warehouse_name.is_none()
            && !self.filters.clear_warehouse_filter
        {
            self.require_warehouse_choice();
            return;
        }
        if self.filters.sku_ids.is_empty()
            && sku_name.is_none()
            && !self.filters.clear_sku_filter
            && input_text.contains("商品")
            && !input_text.contains("全部商品")
        {
            self.clarification("请在查询条件里选择商品，或确认查询全部商品。");
            return;
        }
        if let Some((kind, name)) = warehouse_name
            .map(|name| ("warehouse", name))
            .or_else(|| sku_name.map(|name| ("sku", name)))
        {
            if kind == "warehouse" {
                self.filters.warehouse_ids.clear();
                self.filters.clear_warehouse_filter = false;
                self.mark(Condition::Warehouse, Source::Message);
            } else {
                self.filters.sku_ids.clear();
                self.filters.clear_sku_filter = false;
                self.mark(Condition::Product, Source::Message);
            }
            self.lookup = Some(CatalogueTarget::new(kind, name).call);
            return;
        }
        if self.intent.is_some() {
            self.build_inventory_calls();
        }
    }

    fn build_inventory_calls(&mut self) {
        self.mark_inventory_defaults();
        let mut calls = Vec::new();
        for period in self.window.iter().chain(self.comparison.iter()) {
            let mut args = json!({"start":period.start_inclusive,"end":period.end_exclusive,"timezone":period.timezone});
            if !self.filters.warehouse_ids.is_empty() {
                args["warehouse_ids"] = json!(self.filters.warehouse_ids);
            }
            if !self.filters.sku_ids.is_empty() {
                args["sku_ids"] = json!(self.filters.sku_ids);
            }
            if self.filters.inventory_grouping == Some(InventoryGrouping::Warehouse) {
                args["group_by"] = json!("warehouse");
            }
            if Tool::InventoryPeriodSummary.validate(&args).is_err() {
                self.clarification("请将库存查询拆分为不超过 366 天的期间。");
                return;
            }
            calls.push(Call {
                tool: Tool::InventoryPeriodSummary,
                args,
            });
        }
        self.calls = calls;
    }

    pub fn period(&self, call: &Call) -> (Option<&Window>, Option<PeriodRole>) {
        if call.tool != Tool::InventoryPeriodSummary {
            return (self.window.as_ref(), None);
        }
        let Some(comparison) = &self.comparison else {
            return (self.window.as_ref(), None);
        };
        if timestamp(&call.args["start"]) == Some(comparison.start_inclusive)
            && timestamp(&call.args["end"]) == Some(comparison.end_exclusive)
        {
            (Some(comparison), Some(PeriodRole::Comparison))
        } else {
            (self.window.as_ref(), Some(PeriodRole::Primary))
        }
    }

    pub fn time_choices(&self) -> Vec<TimeChoice> {
        let choice = |label: &'static str, window: &Window| TimeChoice {
            label: label.into(),
            window: window.clone(),
        };
        if let Some(LossDetails::Choose { choices, .. }) = &self.loss_details {
            choices.iter().map(|period| period.choice.clone()).collect()
        } else if let Some(accounting) = &self.accounting_choices {
            let mut choices = vec![choice("自然月", &accounting.month)];
            if let Some(fiscal) = &accounting.fiscal {
                choices.push(choice("企业账期", fiscal));
            }
            choices
        } else if self.pending_comparison_shift {
            self.window
                .iter()
                .map(|window| choice("本期", window))
                .chain(
                    self.comparison
                        .iter()
                        .map(|window| choice("对照期", window)),
                )
                .collect()
        } else {
            vec![]
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct AccountingChoices {
    month: Window,
    fiscal: Option<Window>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodRole {
    Primary,
    Comparison,
}

#[derive(Clone, Copy)]
pub enum LossDetailRequest {
    Latest,
    Period(PeriodRole),
}

impl LossDetailRequest {
    pub fn parse(text: &str) -> Option<Self> {
        let label = text
            .trim()
            .trim_end_matches(['。', '！', '!', '？', '?'])
            .trim_end();
        Some(match label {
            "看报损单" | "看看报损单" | "查看报损单" | "报损单明细" | "看报损明细"
            | "查看报损明细" => Self::Latest,
            "看本期报损单" | "查看本期报损单" => Self::Period(PeriodRole::Primary),
            "看对照期报损单" | "查看对照期报损单" => {
                Self::Period(PeriodRole::Comparison)
            }
            _ => return None,
        })
    }

    pub fn includes(self, report: &Evidence) -> bool {
        match self {
            Self::Latest => true,
            Self::Period(selected) => report.period_role == Some(selected),
        }
    }
}

impl PeriodRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Primary => "本期",
            Self::Comparison => "对照期",
        }
    }
}

static NAMED_FILTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?:商品|仓库)\s*[“「『"]([^”」』"\n]{1,100})[”」』"]|(?:只看|换成)\s*([\p{L}\p{N}_-]{1,32})\s*仓"#
).unwrap()
});

static SPOKEN_INVENTORY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:请)?\s*(?:帮我|给我)?\s*(?:改看|改查|查询|查看|查一下|看一下|查查|看看|看下|查|看)?\s*",
        r"(?P<scope>[^，,。；;！!？?\n]{0,160}?)(?:期末库存|净报损|库存|在库|报损|损耗)",
        r"(?:\s*(?:和|与|及)\s*(?:期末库存|净报损|库存|报损|损耗))?",
        r"\s*(?:是?多少(?:件)?|情况|有多少(?:件)?|呢|怎么样|排行)?[。！!？?]?$"
    ))
    .unwrap()
});

static SPOKEN_TOPIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:请)?\s*(?:帮我|给我)?\s*(?:查询|查看|查一下|看一下|查查|看看|看下|查|看)?\s*",
        r"(?P<scope>[^，,。；;！!？?\n]{1,160}?)\s*(?:的?情况(?:怎么样)?|怎么样)[。！!？?]?$"
    ))
    .unwrap()
});

static SPOKEN_PERIOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"上周[一二三四五六日天]?|[本这]周[一二三四五六日天]?|上个月|这个月|[上本]月|昨天|今天|[今去]年").unwrap()
});

static INVENTORY_METRIC_REPLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:查|看)?\s*(?:期末库存|库存|净报损|损耗|报损)",
        r"(?:\s*(?:和|与|及)\s*(?:期末库存|库存|净报损|损耗|报损))?",
        r"(?:[，,]\s*(?:件数|数量)(?:和|及)(?:金额|成本)(?:都要)?)?[。！!？?]?$"
    ))
    .unwrap()
});

fn product_name<'a>(scope: &'a str, period: Option<&str>) -> Option<&'a str> {
    let scope = scope.trim().trim_end_matches('的').trim_end();
    let name = period
        .filter(|term| !term.is_empty())
        .map_or(scope, |term| {
            scope
                .strip_prefix(term)
                .or_else(|| scope.strip_suffix(term))
                .unwrap_or(scope)
        });
    let name = name.trim().trim_matches('的').trim();
    let generic = [
        "全部", "所有", "总", "整体", "全仓", "企业", "当前", "现在", "期末", "净", "累计",
    ];
    let query_words = [
        "对比",
        "比较",
        "再往前",
        "改查",
        "改看",
        "汇总",
        "请问",
        "商品",
        "仓库",
        "情况",
    ];
    (!name.is_empty()
        && name.chars().count() <= 100
        && !generic.contains(&name)
        && !query_words.iter().any(|term| name.contains(term))
        && name.chars().all(|c| {
            c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')' | '（' | '）')
        }))
    .then_some(name)
}

pub fn inventory_topic(text: &str) -> bool {
    let text = text.trim();
    if let Some(scope) = SPOKEN_TOPIC
        .captures(text)
        .and_then(|matched| matched.name("scope"))
    {
        let scope = scope.as_str().trim().trim_end_matches('的').trim_end();
        return NAMED_FILTER.is_match(scope)
            || SPOKEN_PERIOD.find(scope).is_some_and(|period| {
                let period = period.as_str();
                (scope.starts_with(period) || scope.ends_with(period))
                    && product_name(scope, Some(period)).is_some()
            });
    }
    if NAMED_FILTER.find_iter(text).take(2).count() != 2 {
        return false;
    }
    let remaining = NAMED_FILTER.replace_all(text, " ");
    let remaining = SPOKEN_PERIOD.replace_all(&remaining, " ");
    remaining
        .trim_matches(|c: char| c.is_whitespace() || "，,。！!？?的".contains(c))
        .is_empty()
}

pub fn continues_inventory_metric(text: &str, prior: Option<&Plan>) -> bool {
    prior.is_some_and(|previous| previous.awaiting_inventory_metric)
        && (INVENTORY_METRIC_REPLY.is_match(text.trim())
            || matches!(
                text.trim().trim_end_matches(['。', '！', '!', '？', '?']),
                "对" | "是" | "是的"
            ))
}

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}").unwrap()
});

static PURCHASE_DOC_NO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"采购(?:订单|单)(?:号)?\s*[：:#]?\s*(?:[「“"]([^」”"\n]+)[」”"]|([A-Za-z0-9][A-Za-z0-9_.-]*))"#).unwrap()
});

static OWN_ACCOUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:我(?:的|本人|自己)?|本人)(?:的|目前|现在|当前|\s){0,8}(?:登录)?(?:账号|账户)")
        .unwrap()
});

fn asks_stock_availability(text: &str) -> bool {
    ["可配量", "可配库存", "可用库存", "可供调动"]
        .iter()
        .any(|term| text.contains(term))
        || (text.contains("库存") || text.contains("预留") || text.contains("在库"))
            && ["可用量", "可配", "可用"]
                .iter()
                .any(|term| text.contains(term))
}

fn names_purchase(text: &str) -> bool {
    ["采购单", "采购订单", "采购款"]
        .iter()
        .any(|term| text.contains(term))
}

fn purchase_money_question(text: &str) -> bool {
    names_purchase(text)
        && [
            "应付",
            "返款",
            "付款",
            "付清",
            "付了",
            "实付",
            "已付款",
            "付过",
            "结清",
        ]
        .iter()
        .any(|term| text.contains(term))
}

fn purchase_and_own_account(text: &str) -> bool {
    names_purchase(text)
        && OWN_ACCOUNT.is_match(text)
        && !text.contains("他人")
        && (purchase_money_question(text) || text.contains("收货"))
}

pub(crate) fn input_ids(text: &str) -> BTreeSet<Uuid> {
    UUID.find_iter(text)
        .filter_map(|id| Uuid::parse_str(id.as_str()).ok())
        .collect()
}

pub(crate) fn finance_status_change(text: &str) -> Option<bool> {
    if [
        "包含已核销",
        "包括已核销",
        "不限核销",
        "全部核销状态",
        "全部应收",
        "全部应付",
    ]
    .iter()
    .any(|term| text.contains(term))
    {
        Some(false)
    } else if ["未核销", "待核销", "未结清"]
        .iter()
        .any(|term| text.contains(term))
    {
        Some(true)
    } else {
        None
    }
}

pub fn classify(text: &str) -> Option<Intent> {
    use Intent::*;
    let text = NAMED_FILTER.replace_all(text, " ");
    let has = |words: &[&str]| words.iter().any(|term| text.contains(term));
    let stock = has(&["库存", "在库", "期末"]) || asks_stock_availability(&text);
    let loss = has(&["损耗", "报损"]);
    Some(if stock && loss {
        InventoryAndLoss
    } else if loss {
        Loss
    } else if stock {
        Inventory
    } else if purchase_and_own_account(&text) {
        if purchase_money_question(&text) {
            Funds
        } else {
            Purchase
        }
    } else if has(&["成员", "岗位", "权限"]) {
        Member
    } else if has(&["账号", "账户状态"]) {
        Account
    } else if purchase_money_question(&text) {
        Funds
    } else if has(&["应付", "采购欠款"]) && !has(&["付清", "付了", "实付"]) {
        Payables
    } else if has(&["应收", "客户欠款"]) && !has(&["收齐", "实收"]) {
        Receivables
    } else if has(&["账单", "对账差异"]) && has(&["渠道", "支付", "微信", "支付宝", "银联"])
    {
        Differences
    } else if (text.contains("采购") && has(&["结清", "已付款", "付过", "付款进度"]))
        || has(&[
            "付款", "支付", "付清", "收款", "退款", "资金", "实付", "实收",
        ])
    {
        Funds
    } else if has(&["核销", "反核销"]) {
        Allocation
    } else if has(&["采购", "收货"]) {
        Purchase
    } else if has(&["销售", "发货"]) {
        Sales
    } else if has(&["批次", "追溯", "召回"]) {
        Lot
    } else if has(&["对账", "差异"]) {
        Differences
    } else {
        return None;
    })
}

pub fn is_followup(text: &str) -> bool {
    if matches!(
        text,
        "自然月" | "按自然月" | "企业账期" | "按企业账期" | "财务账期" | "按财务账期"
    ) {
        return true;
    }
    [
        "按已选范围继续",
        "只看",
        "改查",
        "改看",
        "截至",
        "刚才",
        "哪批",
        "哪一批",
        "今天",
        "本周",
        "上周",
        "本月",
        "上月",
        "往前",
        "再往前",
        "本期",
        "对照期",
        "继续",
        "呢",
        "报损单",
    ]
    .iter()
    .any(|word| text.starts_with(word) || text.ends_with(word))
}

#[derive(Clone, Copy)]
pub struct Calendar {
    pub received_at: DateTime<Utc>,
    pub timezone: Tz,
    pub week: Weekday,
    pub turn: i64,
    pub revision: i64,
    pub previous_accounting_period: Option<AccountingPeriod>,
}

impl Calendar {
    fn pin(self, mut window: Window) -> Window {
        if window.turn == self.turn {
            window.calendar_revision.get_or_insert(self.revision);
        }
        window
    }

    fn resolve(
        self,
        text: &str,
        zone: Tz,
        plan: &mut Plan,
        prior: Option<&Plan>,
        previous: Option<&Window>,
    ) -> Resolution {
        use Resolution::*;
        let fiscal = || {
            self.previous_accounting_period.and_then(|period| {
                period.window(
                    self.received_at,
                    self.timezone,
                    self.turn,
                    self.revision,
                    "上一企业账期",
                )
            })
        };
        let month_answer = matches!(text, "自然月" | "按自然月");
        let fiscal_answer = matches!(text, "企业账期" | "按企业账期" | "财务账期" | "按财务账期");
        if month_answer || fiscal_answer {
            let stored = prior.and_then(|prior| prior.accounting_choices.as_ref());
            let selected = if month_answer {
                stored.map(|choices| &choices.month)
            } else {
                stored.and_then(|choices| choices.fiscal.as_ref())
            };
            return selected
                .cloned()
                .map_or(Clarify("请指定需要查询的月份或账期。"), Resolved);
        }
        if text.contains("CST") {
            return Clarify("请提供明确的地区时区。");
        }
        let named_fiscal = [
            "企业账期",
            "财务账期",
            "上个账期",
            "上一账期",
            "上一个账期",
            "上期账期",
        ]
        .iter()
        .any(|name| text.contains(name));
        if named_fiscal {
            if !["上一", "上期", "上个"]
                .iter()
                .any(|prefix| text.contains(prefix))
            {
                return Clarify("请指定要查询的账期，例如“上个账期”。");
            }
            return fiscal().map_or(
                Clarify("当前账期日历未覆盖上一期，请指定日期或改查自然月。"),
                Resolved,
            );
        }
        if text.contains("上一期") || text.contains("上期") {
            let Resolved(natural) =
                resolve("上个月", self.received_at, zone, self.week, self.turn, None)
            else {
                return Clarify("请给出要查询的日期范围。");
            };
            let month = self.pin(natural);
            if text.contains("自然月") {
                return Resolved(month);
            }
            let fiscal = fiscal();
            let prompt = if fiscal.is_some() {
                "上一期按自然月还是企业账期计算？"
            } else {
                "当前账期日历未覆盖上一期。请选择自然月，或输入明确的日期范围。"
            };
            plan.accounting_choices = Some(AccountingChoices { month, fiscal });
            return Clarify(prompt);
        }
        let resolve_time = if matches!(
            plan.intent,
            Some(Intent::Payables | Intent::Receivables | Intent::Allocation)
        ) {
            resolve_cutoff
        } else {
            resolve
        };
        match resolve_time(text, self.received_at, zone, self.week, self.turn, previous) {
            Resolved(window) => Resolved(self.pin(window)),
            other => other,
        }
    }

    fn bind_finance_cutoff(
        self,
        text: &str,
        zone: Tz,
        plan: &mut Plan,
        prior: Option<&Plan>,
        args: &mut Value,
    ) -> Result<(), &'static str> {
        let previous = prior.and_then(|plan| plan.window.as_ref());
        match self.resolve(text, zone, plan, prior, previous) {
            Resolution::Resolved(window)
                if matches!(window.expression.as_str(), "当前" | "截至现在") => {}
            Resolution::Resolved(window) if window.end_exclusive <= self.received_at => {
                args["as_of"] = json!(window.end_exclusive);
                plan.mark(
                    Condition::Window,
                    if previous == Some(&window) {
                        Source::inherited()
                    } else {
                        Source::Message
                    },
                );
                plan.window = Some(window);
            }
            Resolution::Resolved(_) => return Err("请选择已结束的日期或明确的历史截止时刻。"),
            Resolution::Clarify(reason) => return Err(reason),
            Resolution::Absent => {}
        }
        Ok(())
    }
}

pub fn plan(
    input: &Input,
    prior: Option<&Plan>,
    inferred: Option<Intent>,
    calendar: Calendar,
    default_warehouse: Option<Uuid>,
) -> Plan {
    plan_query(input, prior, inferred, calendar, default_warehouse, false)
}

pub(crate) fn plan_query(
    input: &Input,
    prior: Option<&Plan>,
    inferred: Option<Intent>,
    calendar: Calendar,
    default_warehouse: Option<Uuid>,
    continue_confirmed: bool,
) -> Plan {
    let Calendar {
        received_at,
        timezone,
        week,
        turn,
        ..
    } = calendar;
    use Intent::*;
    let input_text = input.text.trim();
    let prior = prior.filter(|_| !input.start_new_task);
    let ids = input_ids(input_text);
    let previous_sales_order = prior
        .filter(|previous| previous.intent == Some(Sales))
        .and_then(|previous| {
            previous.calls.iter().find(|call| {
                call.tool == Tool::OrderFulfillment && call.args["order_kind"] == "sales"
            })
        })
        .and_then(|call| call.args["order_id"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok());
    let sales_documents_requested = ["退货", "退回", "退款", "哪次发货", "哪笔发货"]
        .iter()
        .any(|term| input_text.contains(term));
    let follows_sales = sales_documents_requested
        && previous_sales_order.is_some()
        && input.context.reference.is_none()
        && ids.is_empty()
        && !["采购", "供应商", "退供"]
            .iter()
            .any(|term| input_text.contains(term));
    let explicit_sales = input
        .context
        .reference
        .as_ref()
        .is_some_and(|reference| reference.kind == ReferenceKind::SalesOrder)
        || !ids.is_empty()
            && ["销售单", "SO-", "so-"]
                .iter()
                .any(|term| input_text.contains(term));
    let classified = if sales_documents_requested && (follows_sales || explicit_sales) {
        Some(Sales)
    } else {
        classify(input_text)
    };
    let new_topic = !continue_confirmed
        && classified.is_none()
        && input.context.reference.is_none()
        && input.resume_from_run_id.is_none()
        && inventory_topic(input_text);
    let pending_metric = prior.filter(|_| continues_inventory_metric(input_text, prior));
    let followup = prior.filter(|_| {
        !new_topic
            && (continue_confirmed
                || follows_sales
                || pending_metric.is_some()
                || is_followup(input_text)
                || input.context.reference.is_some()
                || input.context.clears_scope()
                || input.context.inventory_grouping.is_some()
                || input.resume_from_run_id.is_some())
    });
    let inferred = inferred.filter(|_| {
        !new_topic && pending_metric.is_none() && !purchase_and_own_account(input_text)
    });
    let previous_intent = followup.and_then(|previous| previous.intent);
    let intent = inferred.or(classified).or(previous_intent).or_else(|| {
        input
            .context
            .reference
            .as_ref()
            .and_then(|reference| match reference.kind {
                ReferenceKind::PurchaseOrder => Some(Purchase),
                ReferenceKind::SalesOrder => Some(Sales),
                ReferenceKind::Lot => Some(Lot),
                ReferenceKind::Instruction | ReferenceKind::ChannelPayment => Some(Funds),
                ReferenceKind::OpenItem => Some(Allocation),
                _ => None,
            })
    });
    let inherited = followup.filter(|previous| {
        previous.intent == intent
            || previous.intent.is_some_and(Intent::inventory)
                && intent.is_some_and(Intent::inventory)
    });
    let mut filters = input.context.clone();
    if let Some(prior) = inherited {
        filters.inherit(&prior.filters);
    }
    if follows_sales && filters.reference.is_none() {
        filters.reference = previous_sales_order.map(|id| Reference {
            kind: ReferenceKind::SalesOrder,
            id,
        });
    }
    let mut plan = Plan::empty(intent, filters);
    plan.uses_previous = inherited.is_some() || pending_metric.is_some();
    plan.mark_input_filters(input, inherited);
    if intent.is_some() {
        let source = if continue_confirmed && previous_intent == intent {
            Source::inherited()
        } else if inferred.is_some() {
            Source::Model
        } else if classified.is_some() {
            Source::Message
        } else if previous_intent.is_some() {
            Source::inherited()
        } else {
            Source::Message
        };
        plan.mark(Condition::Intent, source);
    }
    if input.resume_from_run_id.is_some() && !intent.is_some_and(Intent::inventory) {
        plan.clarification("请继续指定轮次的库存或报损查询，或移除历史引用再提问。");
        return plan;
    }
    if input.context.inventory_grouping.is_some()
        && !intent.is_some_and(Intent::inventory)
        && pending_metric.is_none()
        && !new_topic
    {
        plan.clarification("请说明要按仓库查看哪个期间的库存或报损。");
        return plan;
    }
    if input.context.clears_scope() {
        let conflicts = (input.context.clear_warehouse_filter
            && (!input.context.warehouse_ids.is_empty()
                || (input_text.contains('仓')
                    && (input_text.contains("只看") || input_text.contains("换成")))))
            || (input.context.clear_sku_filter && !input.context.sku_ids.is_empty())
            || NAMED_FILTER.find_iter(input_text).any(|matched| {
                if matched.as_str().starts_with("商品") {
                    input.context.clear_sku_filter
                } else {
                    input.context.clear_warehouse_filter
                }
            });
        if conflicts {
            plan.clarification("请选择保留哪个筛选条件，或明确查询全部范围。");
            return plan;
        }
        if !intent.is_some_and(Intent::inventory) && pending_metric.is_none() && !new_topic {
            plan.clarification("请说明要继续查询库存还是报损，再调整筛选条件。");
            return plan;
        }
    }
    let zone = input.timezone.unwrap_or(timezone);
    if let Some(previous) = pending_metric {
        plan.filters = previous.filters.clone();
        let intent_source = plan.condition_sources.remove(&Condition::Intent);
        plan.condition_sources
            .clone_from(&previous.condition_sources);
        plan.window = previous.window.clone();
        plan.comparison = previous.comparison.clone();
        plan.mark_inherited_conditions();
        if let Some(source) = intent_source {
            plan.mark(Condition::Intent, source);
        }
        if input.context.inventory_grouping.is_some() {
            plan.filters.inventory_grouping = input.context.inventory_grouping;
            plan.mark(Condition::Grouping, Source::Message);
        }
        if input.context.clear_warehouse_filter {
            plan.filters.warehouse_ids.clear();
            plan.filters.clear_warehouse_filter = true;
            plan.mark(Condition::Warehouse, Source::Message);
        }
        if input.context.clear_sku_filter {
            plan.filters.sku_ids.clear();
            plan.filters.clear_sku_filter = true;
            plan.mark(Condition::Product, Source::Message);
        }
        plan.inherit_catalogue_targets(previous);
        if intent.is_some() {
            if plan.lookup.is_none() && plan.catalogue_pair.is_none() {
                plan.build_inventory_calls();
            }
        } else {
            plan.awaiting_inventory_metric = true;
            plan.clarification("请明确选择期末库存、净报损，或两项都查。");
        }
        return plan;
    }
    let Some(intent) = intent else {
        if new_topic {
            let time_text = NAMED_FILTER.replace_all(input_text, " ");
            let (window, source) = match calendar.resolve(&time_text, zone, &mut plan, None, None) {
                Resolution::Absent => (
                    calendar.resolve("今天", zone, &mut plan, None, None),
                    Source::Default,
                ),
                window => (window, Source::Message),
            };
            match window {
                Resolution::Resolved(window) => {
                    plan.window = Some(window);
                    plan.mark(Condition::Window, source);
                }
                Resolution::Clarify(reason) => {
                    plan.clarification(reason);
                    return plan;
                }
                Resolution::Absent => {}
            }
            if plan.filters.warehouse_ids.is_empty()
                && !plan.filters.clear_warehouse_filter
                && let Some(warehouse) = default_warehouse
            {
                plan.filters.warehouse_ids.push(warehouse);
                plan.mark(Condition::Warehouse, Source::Preference);
            }
            plan.bind_inventory(input, false);
            if plan.clarification.is_some() {
                return plan;
            }
        }
        plan.awaiting_inventory_metric = plan.window.is_some();
        plan.clarification(if plan.awaiting_inventory_metric {
            "你想看这个期间的期末库存，还是净报损？也可以查两项。"
        } else {
            "你想查询库存、报损、批次、订单履约，还是财务或账号状态？"
        });
        return plan;
    };
    if intent.inventory() {
        let question = NAMED_FILTER.replace_all(input_text, " ");
        if asks_stock_availability(&question) {
            plan.clarification("当前对话来源无法核实可配量。请打开「库存余额」，选择对应仓库和商品，查看「可配」列。");
            return plan;
        }
        let mut previous = inherited.and_then(|p| p.window.as_ref());
        let previous_comparison = inherited.and_then(|p| p.comparison.as_ref());
        let picked = inherited.is_some_and(|p| p.pending_comparison_shift)
            && matches!(input_text, "本期" | "对照期");
        let shifting = picked || question.contains("再往前一周");
        if shifting && let Some(comparison) = previous_comparison {
            if question.contains("对照期") {
                previous = Some(comparison);
            } else if !question.contains("本期") {
                plan.window = previous.cloned();
                plan.comparison = Some(comparison.clone());
                plan.mark(Condition::Window, Source::inherited());
                plan.mark(Condition::Comparison, Source::inherited());
                plan.pending_comparison_shift = true;
                plan.clarification("要将哪个查询期间往前移一周？请回复“本期”或“对照期”。");
                return plan;
            }
        }
        let confirmed = inherited
            .filter(|_| input_text == "按已选范围继续")
            .and_then(|p| p.window.clone());
        let resolution = if let Some(result) = compare(&question, received_at, zone, week, turn) {
            match result {
                Ok([primary, comparison]) => {
                    plan.comparison = Some(calendar.pin(comparison));
                    plan.mark(Condition::Comparison, Source::Message);
                    Resolution::Resolved(calendar.pin(primary))
                }
                Err(message) => Resolution::Clarify(message),
            }
        } else {
            let time_text = if picked { "再往前一周" } else { &question };
            confirmed.map(Resolution::Resolved).unwrap_or_else(|| {
                calendar.resolve(time_text, zone, &mut plan, inherited, previous)
            })
        };
        let (window, time_source) = match resolution {
            Resolution::Resolved(window) => {
                let source = if previous == Some(&window) {
                    Source::inherited()
                } else {
                    Source::Message
                };
                (window, source)
            }
            Resolution::Absent => match calendar.resolve("今天", zone, &mut plan, None, None) {
                Resolution::Resolved(window) => (window, Source::Default),
                _ => {
                    plan.clarification("请指定一个已开始的统计期间。");
                    return plan;
                }
            },
            Resolution::Clarify(text) => {
                plan.clarification(text);
                return plan;
            }
        };
        if plan.comparison.is_none() && !shifting && previous == Some(&window) {
            plan.comparison = previous_comparison.cloned();
            if plan.comparison.is_some() {
                plan.mark(Condition::Comparison, Source::inherited());
            }
        }
        if question.contains("最大") || question.contains("排行") {
            if plan.filters.inventory_grouping == Some(InventoryGrouping::Warehouse) {
                plan.clarification("请选择按仓库查看汇总，或查看整个查询范围的批次排行。");
                return plan;
            }
            if intent == Inventory {
                plan.clarification("请说明按哪个库存指标排行。");
                return plan;
            }
            let by_cost = question.contains("金额") || question.contains("成本");
            plan.rank_by = Some(if by_cost { "cost" } else { "quantity" }.into());
            let specifies_order = by_cost || question.contains("数量") || question.contains("件数");
            plan.mark(
                Condition::Ranking,
                if specifies_order {
                    Source::Message
                } else {
                    Source::Default
                },
            );
        } else if continue_confirmed
            || input_text == "按已选范围继续"
            || input.resume_from_run_id.is_some()
            || input.context.clears_scope()
        {
            if input.context.inventory_grouping.is_none() {
                plan.rank_by = inherited.and_then(|p| p.rank_by.clone());
                if plan.rank_by.is_some() {
                    plan.mark(Condition::Ranking, Source::inherited());
                }
            }
        }
        if plan.comparison.is_some() && plan.rank_by.is_some() {
            plan.clarification("请为损耗排行选定一个查询期间。");
            return plan;
        }
        plan.window = Some(window);
        plan.mark(Condition::Window, time_source);
        let choosing = inherited.is_some_and(|previous| previous.choose_warehouse);
        let pending_warehouse = inherited.is_some_and(|prior| {
            prior.catalogue_pair.is_some()
                || prior
                    .lookup
                    .as_ref()
                    .is_some_and(|call| call.args["kind"] == "warehouse")
        });
        if plan.filters.warehouse_ids.is_empty()
            && !plan.filters.clear_warehouse_filter
            && !choosing
            && !pending_warehouse
            && (inherited.is_none() || plan.filters.inventory_grouping.is_none())
            && let Some(warehouse) = default_warehouse
        {
            plan.filters.warehouse_ids.push(warehouse);
            plan.mark(Condition::Warehouse, Source::Preference);
        }
        plan.bind_inventory(input, choosing);
        if let Some(previous) = inherited {
            plan.inherit_unresolved_catalogue(previous);
        }
        return plan;
    }
    let candidate = plan.filters.reference.clone();
    let raw_id = (ids.len() == 1).then(|| *ids.first().unwrap());
    let reference = |kind| {
        candidate
            .as_ref()
            .and_then(|r| (r.kind == kind).then_some(r.id))
            .or(raw_id)
    };
    match intent {
        Lot | RecallReason => match reference(ReferenceKind::Lot) {
            Some(id) => {
                let mut args = json!({"lot_id":id,"limit":25});
                if intent == RecallReason {
                    args["recall_only"] = json!(true);
                }
                if !plan.filters.warehouse_ids.is_empty() {
                    args["warehouse_ids"] = json!(plan.filters.warehouse_ids);
                }
                plan.call(Tool::LotTrace, args);
            }
            None if intent == RecallReason => {
                plan.clarification("请选择要核对召回原因的批次，或从库存批次打开经营对话。")
            }
            None => plan.clarification("请选择要追溯的批次，或提供批次 ID。"),
        },
        Purchase | Sales => {
            let (name, kind) = if intent == Purchase {
                ("purchase", ReferenceKind::PurchaseOrder)
            } else {
                ("sales", ReferenceKind::SalesOrder)
            };
            match reference(kind) {
                Some(id) => {
                    let mut args = json!({"order_kind":name,"order_id":id});
                    if intent == Sales && sales_documents_requested {
                        args["include_sales_documents"] = json!(true);
                        if input_text.contains("退款") {
                            plan.missing.push(
                                "销售退货记录可定位原发货。核实实际退款还需要对应的财务退款凭证。"
                                    .into(),
                            );
                        }
                    }
                    if intent == Sales && plan.filters.reference.is_none() {
                        plan.filters.reference = Some(Reference { kind, id });
                        plan.mark(Condition::Reference, Source::Message);
                    }
                    plan.call(Tool::OrderFulfillment, args);
                }
                None => plan.clarification("请从业务页面带入订单，或提供明确的订单 ID。"),
            }
        }
        Payables | Receivables => {
            let mut args =
                json!({"book":if intent == Payables {"supplier"} else {"customer"},"limit":25});
            if let Some(direction) = inherited
                .and_then(|previous| {
                    previous
                        .calls
                        .iter()
                        .find(|call| call.tool == Tool::FinanceOpenItems)
                })
                .and_then(|call| call.args.get("direction"))
            {
                args["direction"] = direction.clone();
            }
            if !ids.is_empty() && input.context.reference.is_none() {
                let matched = match (
                    raw_id,
                    input_text.contains("往来单位"),
                    input_text.contains("过账记录") || input_text.contains("过账号"),
                ) {
                    (Some(id), true, false) => Some((ReferenceKind::Partner, "partner_id", id)),
                    (Some(id), false, true) => Some((ReferenceKind::Posting, "posting_id", id)),
                    _ => None,
                };
                let Some((kind, field, id)) = matched else {
                    plan.clarification(
                        "请在编号前注明「往来单位」或「过账记录」，以便核对正确对象。",
                    );
                    return plan;
                };
                args[field] = json!(id);
                plan.filters.reference = Some(Reference { kind, id });
                plan.mark(Condition::Reference, Source::Message);
            } else if let Some(target) = candidate.as_ref() {
                match target.kind {
                    ReferenceKind::Posting => args["posting_id"] = json!(target.id),
                    ReferenceKind::Partner => args["partner_id"] = json!(target.id),
                    _ => {
                        plan.clarification("请指定往来单位或过账记录。");
                        return plan;
                    }
                }
            }
            if let Err(reason) =
                calendar.bind_finance_cutoff(input_text, zone, &mut plan, inherited, &mut args)
            {
                plan.clarification(reason);
                return plan;
            }
            plan.call(Tool::FinanceOpenItems, args);
        }
        Allocation => {
            let Some(id) = reference(ReferenceKind::OpenItem) else {
                plan.clarification("请提供要核对的应收或应付项目 ID。");
                return plan;
            };
            let mut args = json!({"item_id":id,"limit":25});
            if let Err(reason) =
                calendar.bind_finance_cutoff(input_text, zone, &mut plan, inherited, &mut args)
            {
                plan.clarification(reason);
                return plan;
            }
            plan.call(Tool::FinanceAllocationTrace, args);
        }
        Funds => {
            let refund_balance = ["可退", "退款额度", "退款汇总", "原收款"]
                .iter()
                .any(|word| input_text.contains(word))
                || candidate
                    .as_ref()
                    .is_some_and(|item| item.kind == ReferenceKind::ChannelPayment);
            if refund_balance {
                if ["截至", "历史", "上周", "昨天", "上月"]
                    .iter()
                    .any(|word| input_text.contains(word))
                {
                    plan.clarification("渠道暂只能核对当前可退额度，请确认是否改查当前状态。");
                } else if let Some(Reference {
                    kind: ReferenceKind::Instruction,
                    id,
                }) = candidate.as_ref()
                {
                    plan.call(
                        Tool::FinanceInstructionStatus,
                        json!({"instruction_id":id,"include_refund_balance":true}),
                    );
                } else if let Some(id) = reference(ReferenceKind::ChannelPayment) {
                    plan.call(
                        Tool::PaymentRefundSummary,
                        json!({"payment_id":id,"limit":25}),
                    );
                } else {
                    plan.clarification("请提供原收款 ID，以核对累计退款和当前可退额度。");
                }
            } else if let Some(id) = reference(ReferenceKind::Instruction) {
                plan.call(Tool::FinanceInstructionStatus, json!({"instruction_id":id}));
                if input_text.contains("渠道") {
                    plan.call(Tool::PaymentOperationStatus, json!({"instruction_id":id}));
                }
            } else if let Some(Reference {
                kind: ReferenceKind::PurchaseOrder,
                id,
            }) = candidate
            {
                let time_text = PURCHASE_DOC_NO.replace(input_text, " ");
                if let Err(reason) = plan.bind_purchase_cutoff(&time_text, calendar) {
                    plan.clarification(reason);
                    return plan;
                }
                plan.purchase_order_call(id);
            } else {
                plan.clarification("请提供资金指令 ID，或从采购页面带入要核对的采购单。");
            }
        }
        Account => {
            if input_text.contains("他人") || input_text.contains("供应商") || !ids.is_empty()
            {
                plan.clarification("请通过已授权的成员记录选择要核验的账号。");
            } else {
                plan.call(Tool::AccountSelfStatus, json!({}));
            }
        }
        Member => match candidate {
            Some(Reference {
                kind: ReferenceKind::PsiMember,
                id,
            }) => plan.call(
                Tool::PsiMemberScope,
                json!({"member_id":id,"include_target_ref":true}),
            ),
            Some(Reference {
                kind: ReferenceKind::FinanceMember,
                id,
            }) => plan.call(
                Tool::FinanceMemberScope,
                json!({"member_id":id,"include_target_ref":true}),
            ),
            _ => plan.clarification("请选择要核对的进销存或财务成员记录。"),
        },
        Differences => {
            if let Some(statement) = input.context.payment_statement.as_ref() {
                let args = json!(statement);
                if Tool::PaymentStatementDifferences.validate(&args).is_ok() {
                    plan.call(Tool::PaymentStatementDifferences, args);
                } else {
                    plan.clarification("请核对商户引用、账单日期、类型和范围。");
                }
            } else if ["渠道", "支付", "微信", "支付宝", "银联"]
                .iter()
                .any(|word| input_text.contains(word))
            {
                plan.clarification("请在查询条件中指定渠道商户、账单日、账单类型和范围。");
            } else {
                plan.call(Tool::FinanceDifferences, json!({"limit":25}));
            }
        }
        Inventory | Loss | InventoryAndLoss => unreachable!(),
    }
    if matches!(intent, Purchase | Funds)
        && purchase_and_own_account(input_text)
        && plan
            .calls
            .iter()
            .any(|call| call.tool == Tool::OrderFulfillment)
    {
        plan.call(Tool::AccountSelfStatus, json!({}));
    }
    if raw_id.is_some()
        && plan.filters.reference.is_none()
        && plan.calls.iter().any(|call| {
            matches!(
                call.tool,
                Tool::LotTrace
                    | Tool::OrderFulfillment
                    | Tool::FinanceAllocationTrace
                    | Tool::FinanceInstructionStatus
                    | Tool::PaymentRefundSummary
            )
        })
    {
        plan.mark(Condition::Reference, Source::Message);
    }
    plan
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Fact {
    pub label: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub evidence_id: Uuid,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<Uuid>,
    pub cost: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Target {
    pub service: String,
    pub kind: String,
    pub id: Uuid,
    pub org_id: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WarehouseScope {
    Enterprise,
    SelectedWarehouses,
}

impl WarehouseScope {
    pub fn from_receipt(data: &Value) -> Option<Self> {
        match data["scope"]["coverage"].as_str()? {
            "enterprise" => Some(Self::Enterprise),
            "selected_warehouses" => Some(Self::SelectedWarehouses),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvidenceCutoff {
    pub end_exclusive: DateTime<Utc>,
    pub timezone: Tz,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WarehouseLabel {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Evidence {
    pub id: Uuid,
    pub call: Call,
    pub read_at: DateTime<Utc>,
    pub source_watermark: Option<String>,
    pub snapshot: Option<Uuid>,
    pub window: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<EvidenceCutoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_role: Option<PeriodRole>,
    pub warehouses: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warehouse_scope: Option<WarehouseScope>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warehouse_labels: Vec<WarehouseLabel>,
    pub consistency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_more_finance_rows: Option<bool>,
    pub target: Option<Target>,
}

impl Evidence {
    pub fn same_finance_query(&self, other: &Self) -> bool {
        if self.call.tool != other.call.tool || !self.call.tool.has_finance_pages() {
            return false;
        }
        let (Some(left), Some(right)) = (self.call.args.as_object(), other.call.args.as_object())
        else {
            return false;
        };
        left.keys()
            .chain(right.keys())
            .filter(|key| key.as_str() != "cursor")
            .all(|key| left.get(key) == right.get(key))
    }

    pub fn is_loss_detail(&self) -> bool {
        self.call.tool == Tool::InventoryEvidencePage && self.call.args["row_kind"] == "net_loss"
    }

    pub fn snapshot_args(&self, limit: i64) -> Value {
        let mut args = json!({"evidence_ref":self.snapshot,"limit":limit});
        if self.is_loss_detail() {
            args["row_kind"] = json!("net_loss");
        }
        args
    }

    pub fn review_call(&self) -> Call {
        if self.snapshot.is_some() {
            Call {
                tool: Tool::InventoryEvidencePage,
                args: self.snapshot_args(1),
            }
        } else {
            self.call.clone()
        }
    }

    pub fn current_cost(&self, data: &Value, org: Uuid) -> Result<bool, Error> {
        if let Some(snapshot) = self.snapshot {
            let window = self.window.as_ref().ok_or(Error::Unavailable)?;
            if !inventory_matches(data, window, snapshot, &self.warehouses)
                || (self.call.tool == Tool::InventoryPeriodSummary
                    && data["scope"]["group_by"] != self.call.args["group_by"])
                || data["source_watermark"].as_str() != self.source_watermark.as_deref()
                || timestamp(&data["read_at"]) != Some(self.read_at)
                || self
                    .warehouse_scope
                    .is_some_and(|scope| WarehouseScope::from_receipt(data) != Some(scope))
            {
                return Err(Error::Hidden);
            }
            if self.is_loss_detail()
                && (data["row_kind"] != "net_loss"
                    || data["items"]
                        .as_array()
                        .is_none_or(|rows| rows.iter().any(|row| !is_loss_row(row))))
            {
                return Err(Error::Unavailable);
            }
            Ok(data["cost_visible"] == true)
        } else {
            let (current, facts, _) = check_result(&self.call, data, None, org, None)?;
            let matches = self.consistency.as_ref().is_some_and(|stored| {
                current.consistency.as_ref() == Some(stored)
                    || (matches!(
                        self.call.tool,
                        Tool::FinanceInstructionStatus | Tool::PaymentOperationStatus
                    ) && !stored.contains(':')
                        && *stored == observation_digest(self.call.tool, data, &facts, true))
            });
            if !matches
                || self.cutoff.is_some() && self.source_watermark != current.source_watermark
                || self.has_more_finance_rows.is_some()
                    && self.has_more_finance_rows != current.has_more_finance_rows
            {
                return Err(Error::Hidden);
            }
            Ok(true)
        }
    }

    pub fn check_loss_detail(
        &self,
        data: &Value,
        org: Uuid,
    ) -> Result<(Self, Vec<Fact>, Vec<String>), Error> {
        if !self.is_loss_detail()
            || data["source"] != self.call.tool.source()
            || !matches!(data["coverage"].as_str(), Some("complete" | "partial"))
        {
            return Err(Error::Unavailable);
        }
        let cost = self.current_cost(data, org)?;
        let items = data["items"].as_array().ok_or(Error::Unavailable)?;
        if items.len() > 1 {
            return Err(Error::Unavailable);
        }
        let mut evidence = self.clone();
        evidence.id = Uuid::now_v7();
        let empty =
            data["coverage"] == "complete" && items.is_empty() && data["next_cursor"].is_null();
        let facts = if empty {
            vec![Fact {
                label: "报损及冲销过账明细".into(),
                value: "0".into(),
                unit: Some("条".into()),
                evidence_id: evidence.id,
                dependencies: vec![],
                cost: false,
            }]
        } else {
            vec![]
        };
        let mut gaps = Vec::new();
        if data["coverage"] == "partial" {
            gaps.push("原报表快照只覆盖部分已授权的记录或统计区间。".into());
        }
        if !cost {
            gaps.push("报损金额在当前权限下不可见。".into());
        }
        Ok((evidence, facts, gaps))
    }

    pub fn public(&self) -> Value {
        let mut views = Vec::new();
        if self.snapshot.is_some() || finance_evidence_fields(self.call.tool).is_some() {
            views.push("detail");
        }
        if self.target.is_some() {
            views.push("record");
        }
        let mut descriptor = json!({"evidence_id":self.id,"source":self.call.tool.source(),"tool":self.call.tool.name(),
            "window":self.window,"cutoff":self.cutoff,"period_role":self.period_role,"read_at":self.read_at,"source_watermark":self.source_watermark,
            "warehouse_ids":self.warehouses,"warehouse_scope":self.warehouse_scope,"views":views});
        if let Some(group) = self.call.args.get("group_by") {
            descriptor["group_by"] = group.clone();
        }
        if !self.warehouse_labels.is_empty() {
            descriptor["warehouse_labels"] = json!(self.warehouse_labels);
        }
        descriptor
    }
}

fn is_loss_row(row: &Value) -> bool {
    row["loss"] == true && matches!(row["doc_kind"].as_str(), Some("loss" | "reversal"))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Candidate {
    pub label: String,
    pub text: String,
    pub context: Filters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

static SPECIFICATION_REPLY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)?[\p{L}]{1,8}$").unwrap());

fn catalogue_reply_text(text: &str) -> String {
    let text = text
        .trim()
        .trim_end_matches(['。', '！', '!', '？', '?'])
        .trim();
    let text = text
        .strip_prefix("我选")
        .or_else(|| text.strip_prefix('选'))
        .unwrap_or(text);
    text.trim()
        .trim_end_matches('装')
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn purchase_reply_code(text: &str) -> Option<&str> {
    let text = text
        .trim()
        .trim_end_matches(['。', '！', '!', '？', '?'])
        .trim();
    let code = text
        .strip_prefix("我选")
        .or_else(|| text.strip_prefix('选'))
        .unwrap_or(text)
        .trim();
    (!code.is_empty()
        && code.len() <= 100
        && code.bytes().any(|byte| byte.is_ascii_digit())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)))
    .then_some(code)
}

impl Candidate {
    fn matches_context(&self, filters: &Filters) -> bool {
        if let Some(reference) = &self.context.reference {
            filters
                .reference
                .as_ref()
                .is_some_and(|other| other.kind == reference.kind && other.id == reference.id)
        } else if self.context.sku_ids.is_empty() {
            !self.context.warehouse_ids.is_empty()
                && self.context.warehouse_ids == filters.warehouse_ids
        } else {
            self.context.sku_ids == filters.sku_ids
        }
    }

    fn matches_reply(&self, reply: &str) -> bool {
        !reply.is_empty()
            && [
                Some(self.label.as_str()),
                self.code.as_deref(),
                self.specification.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|option| catalogue_reply_text(option) == reply)
    }

    pub fn matches_current(&self, candidate: &Self) -> bool {
        self.matches_context(&candidate.context)
            && self.label == candidate.label
            && self
                .specification
                .as_ref()
                .is_none_or(|known| candidate.specification.as_ref() == Some(known))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TimeChoice {
    pub label: String,
    pub window: Window,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Answer {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) explanation: Option<explanation::Explanation>,
    pub facts: Vec<Fact>,
    pub evidence: Vec<Value>,
    pub coverage: String,
    pub missing: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choose_warehouse: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<Candidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub time_choices: Vec<TimeChoice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_choices: Vec<crate::recall::Choice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metric_choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_window: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<BusinessAction>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BusinessAction {
    PurchasePayment { order_id: Uuid },
}

fn request_verb(text: &str) -> &str {
    let text = text.trim_end_matches(['。', '？', '?', '！', '!']);
    ["请帮我", "帮我", "麻烦", "请"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .unwrap_or(text)
}

pub fn is_purchase_payment_request(text: &str) -> bool {
    let text: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    matches!(
        request_verb(&text),
        "给供应商付款"
            | "给这家供应商付款"
            | "给供应商转账"
            | "为这张采购单付款"
            | "支付这笔采购款"
            | "支付本单采购款"
            | "申请采购付款"
            | "发起采购付款"
    )
}

pub fn is_receipt_posting_request(text: &str) -> bool {
    let text: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    matches!(
        request_verb(&text),
        "把这批货过账"
            | "将这批货过账"
            | "给这批货过账"
            | "把这张收货单过账"
            | "将这张收货单过账"
            | "给这张收货单过账"
            | "过账这张收货单"
            | "办理收货过账"
            | "收货过账"
    )
}

impl Answer {
    pub fn clarification(text: String) -> Self {
        Self {
            text,
            explanation: None,
            facts: vec![],
            evidence: vec![],
            coverage: "clarification".into(),
            missing: vec![],
            choose_warehouse: false,
            candidates: vec![],
            time_choices: vec![],
            history_choices: vec![],
            metric_choices: vec![],
            metric_window: None,
            action: None,
        }
    }

    pub fn purchase_payment(order: Option<Uuid>) -> Self {
        if let Some(order_id) = order {
            let mut answer = Self::clarification(
                "采购付款由财务岗位办理，办理时需核对采购单和付款凭证。".into(),
            );
            answer.coverage = "complete".into();
            answer.action = Some(BusinessAction::PurchasePayment { order_id });
            answer
        } else {
            Self::clarification("请从采购页面带入要办理的采购单。".into())
        }
    }

    pub fn receipt_posting() -> Self {
        Self::clarification(
            "经营对话只读，这次没有保存或过账。请回到采购收货页面，先保存收货草稿，再从采购原单打开收货单，核对实收数量、仓库和批次后点击「收货过账」。已有草稿时，可直接从原单打开草稿核对。".into(),
        )
    }
    pub fn render(facts: Vec<Fact>, evidence: &[Evidence], mut missing: Vec<String>) -> Self {
        const REPORT_TIMESTAMP_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.f %:z";
        let mut seen = BTreeSet::new();
        missing.retain(|item| seen.insert(item.clone()));
        let finance_labels = finance_evidence_labels(evidence);
        let text = if facts.is_empty() && evidence.iter().any(Evidence::is_loss_detail) {
            "可查看原统计期报损及冲销的过账明细。".into()
        } else if facts.is_empty() {
            "暂时没有可核实的结果。".into()
        } else {
            let mut text = String::new();
            for item in evidence {
                if let Some(window) = &item.window {
                    let start = window.start_inclusive.with_timezone(&window.timezone);
                    let end = window.end_exclusive.with_timezone(&window.timezone);
                    if let Some(role) = item.period_role {
                        text.push_str(role.label());
                        text.push(' ');
                    }
                    text.push_str(&format!(
                        "{} 至 {}（截止不含，{}）。\n",
                        start.format(REPORT_TIMESTAMP_FORMAT),
                        end.format(REPORT_TIMESTAMP_FORMAT),
                        window.timezone
                    ));
                    if item.period_role.is_none() {
                        break;
                    }
                }
            }
            let mut scopes = evidence
                .iter()
                .filter_map(|item| item.warehouse_scope)
                .peekable();
            if scopes.peek().is_some() {
                if evidence
                    .iter()
                    .any(|item| item.call.args["group_by"] == "warehouse")
                {
                    text.push_str("按仓库列示，使用实际过账时间。\n");
                } else if scopes.all(|scope| scope == WarehouseScope::Enterprise) {
                    text.push_str("按过账时间统计企业全仓。\n");
                } else if let Some(warehouse) = evidence
                    .iter()
                    .find(|item| {
                        item.call.args["warehouse_ids"]
                            .as_array()
                            .is_some_and(|ids| ids.len() == 1)
                            && item.warehouse_labels.len() == 1
                    })
                    .and_then(|item| item.warehouse_labels.first())
                {
                    text.push_str(&format!(
                        "仓库范围：{}，按实际过账时间统计。\n",
                        warehouse.name
                    ));
                } else {
                    text.push_str("按可见仓合计，使用实际过账时间。\n");
                }
            }
            for fact in facts.iter().take(8) {
                if let Some(label) = finance_labels.get(&fact.evidence_id) {
                    text.push_str(label);
                    text.push_str(" · ");
                }
                text.push_str(&format!(
                    "{}：{}{}\n",
                    fact.label,
                    fact.value,
                    fact.unit.as_deref().unwrap_or_default()
                ));
            }
            if facts.len() > 8 {
                text.push_str("其余明细见事实列表。");
            }
            text.trim().into()
        };
        let text = match evidence.iter().find_map(|item| item.cutoff.as_ref()) {
            Some(cutoff) => format!(
                "截至 {}（截止不含，{}）。\n{text}",
                cutoff
                    .end_exclusive
                    .with_timezone(&cutoff.timezone)
                    .format(REPORT_TIMESTAMP_FORMAT),
                cutoff.timezone
            ),
            None => text,
        };
        let coverage = if missing.is_empty() {
            "complete"
        } else {
            "partial"
        };
        Self {
            text,
            explanation: None,
            facts,
            evidence: evidence
                .iter()
                .map(|item| {
                    let mut descriptor = item.public();
                    if let Some(label) = finance_labels.get(&item.id) {
                        descriptor["display_label"] = json!(label);
                    }
                    descriptor
                })
                .collect(),
            coverage: coverage.into(),
            missing,
            choose_warehouse: false,
            candidates: vec![],
            time_choices: vec![],
            history_choices: vec![],
            metric_choices: vec![],
            metric_window: None,
            action: None,
        }
    }
}

fn finance_evidence_labels(evidence: &[Evidence]) -> BTreeMap<Uuid, String> {
    let mut labels = BTreeMap::new();
    for (tool, title) in [
        (Tool::FinanceOpenItems, "往来账款"),
        (Tool::FinanceAllocationTrace, "核销记录"),
        (Tool::FinanceSettlementEvidence, "资金凭证"),
    ] {
        let group: Vec<_> = evidence
            .iter()
            .filter(|item| item.call.tool == tool)
            .collect();
        if group.len() > 1 {
            labels.extend(
                group
                    .iter()
                    .enumerate()
                    .map(|(index, item)| (item.id, format!("{title} {}", index + 1))),
            );
        }
    }
    labels
}

pub fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.as_str()?.parse().ok()
}

fn scalar(value: &Value) -> Option<String> {
    if let Some(value) = value.as_str() {
        return (!value.is_empty()
            && value.chars().count() <= 160
            && !value.chars().any(char::is_control))
        .then(|| value.to_owned());
    }
    (value.is_number() || value.is_boolean()).then(|| value.to_string())
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub const FINANCE_INSTRUCTION_CHANNEL_GAP: &str =
    "渠道执行状态未核实；账面状态和指令金额不能证明实际收付。";
pub const FINANCE_INSTRUCTION_CHANNEL_RESTRICTED: &str = "当前权限无法读取这张指令的渠道信息。";

pub fn is_instruction_ledger_fact(fact: &Fact) -> bool {
    matches!(
        fact.label.as_str(),
        "财务资金指令状态" | "指令金额" | "账面已核销"
    ) && !fact.cost
        && fact.dependencies.is_empty()
}

const INVENTORY_COST_GAP: &str = "库存成本和报损金额在当前权限下不可见。";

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
    let mut missing = Vec::new();
    if data["coverage"] == "partial" {
        missing.push("来源只覆盖部分已授权的记录或统计区间。".into());
    }
    let mut facts = vec![];
    let id = Uuid::now_v7();
    let mut add = |label: String, value: &Value, unit: Option<&str>, cost: bool| {
        if let Some(value) = scalar(value) {
            facts.push(Fact {
                label,
                value,
                unit: unit.map(str::to_owned),
                evidence_id: id,
                dependencies: vec![],
                cost,
            });
        }
    };
    let mut window_for_evidence = None;
    let mut warehouse_scope = None;
    let mut warehouse_labels = Vec::new();
    let mut target = None;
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
    match call.tool {
        Tool::InventoryPeriodSummary => {
            let window = window.ok_or(Error::Unavailable)?;
            let scope = WarehouseScope::from_receipt(data).ok_or(Error::Unavailable)?;
            let cost = data["cost_visible"].as_bool().ok_or(Error::Unavailable)?;
            let grouped = call.args["group_by"] == "warehouse";
            if !inventory_matches(data, window, snapshot.unwrap(), &warehouses)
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
            window_for_evidence = Some(window.clone());
            warehouse_scope = Some(scope);
            if let Ok(labels) = serde_json::from_value::<Vec<WarehouseLabel>>(
                data["scope"]["warehouse_labels"].clone(),
            ) && labels.len() == warehouses.len()
                && labels.iter().map(|label| label.id).collect::<BTreeSet<_>>()
                    == warehouses.iter().copied().collect()
                && labels.iter().all(|label| {
                    !label.name.trim().is_empty() && !label.name.chars().any(char::is_control)
                })
            {
                warehouse_labels = labels;
            }
            if !cost {
                missing.push(INVENTORY_COST_GAP.into());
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
                        if data["scope"]["include_transit"] != true
                            || !row["warehouse_id"].is_null()
                        {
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
                        for (label, value, unit) in
                            analysis::inventory_facts(analysis, list, &labels)?
                        {
                            add(label, &value, unit, true);
                        }
                    }
                } else {
                    if list.is_empty() {
                        add("可列出的商品分项".into(), &json!("0"), Some("项"), false);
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
                            add(
                                format!("{item} · 期末库存"),
                                &inventory_quantity(&row["closing_qty"])?,
                                Some(&unit),
                                false,
                            );
                        }
                        if loss {
                            add(
                                format!("{item} · 期间净报损"),
                                &inventory_quantity(&row["loss_qty"])?,
                                Some(&unit),
                                false,
                            );
                        }
                        if cost {
                            if inventory {
                                add(
                                    format!("{item} · 期末库存成本"),
                                    &inventory_amount(&row["closing_value_minor"])?,
                                    Some("元"),
                                    true,
                                );
                            }
                            if loss {
                                add(
                                    format!("{item} · 期间净报损成本"),
                                    &inventory_amount(&row["loss_value_minor"])?,
                                    Some("元"),
                                    true,
                                );
                            }
                        }
                    }
                    if list.len() > 100 {
                        missing.push("仅展示前 100 个分项，请缩小查询范围查看其余结果。".into());
                    }
                }
            } else {
                missing.push("数据水位不足以核实整个期间的库存与报损。".into());
            }
        }
        Tool::InventoryLossRanking => {
            let window = window.ok_or(Error::Unavailable)?;
            if !inventory_matches(data, window, snapshot.unwrap(), &warehouses)
                || data["evidence_ref"] != call.args["evidence_ref"]
                || data["rank_by"] != call.args["rank_by"]
            {
                return Err(Error::Unavailable);
            }
            window_for_evidence = Some(window.clone());
            warehouse_scope = Some(WarehouseScope::from_receipt(data).ok_or(Error::Unavailable)?);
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
                    add(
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
                        .filter(|rank| {
                            *rank > 0 && *rank <= call.args["limit"].as_u64().unwrap_or(5)
                        })
                        .ok_or(Error::Unavailable)?;
                    let unit = scalar(&row["base_unit"])
                        .filter(|_| row["base_unit"].is_string())
                        .ok_or(Error::Unavailable)?;
                    if by_cost {
                        add(
                            format!("{label} · 报损金额第 {rank} 名"),
                            &inventory_amount(&row["loss_value_minor"])?,
                            Some("元"),
                            true,
                        );
                    } else {
                        add(
                            format!("{label} · {unit}组报损数量第 {rank} 名"),
                            &inventory_quantity(&row["loss_qty"])?,
                            Some(&unit),
                            false,
                        );
                    }
                }
            } else if data["coverage"] == "complete" {
                missing.push("数据水位不足以核实整个期间的批次净报损排行。".into());
            }
        }
        Tool::OrderFulfillment => {
            if data["order_id"] != call.args["order_id"]
                || data["order_kind"] != call.args["order_kind"]
            {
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
                add(
                    format!("{line} 行 · {}", if purchase { "已收货" } else { "已发货" }),
                    &inventory_quantity(&row["fulfilled_qty"])?,
                    Some(unit),
                    false,
                );
                add(
                    format!("{line} 行 · 待履约"),
                    &inventory_quantity(&row["remaining_qty"])?,
                    Some(unit),
                    false,
                );
                add(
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
                                add(
                                    format!("退货单 {number} · 本次退回"),
                                    &quantity,
                                    Some(unit),
                                    false,
                                );
                                add(
                                    format!("退货单 {number} · 原发货单"),
                                    &document["original_shipment_no"],
                                    None,
                                    false,
                                );
                            }
                            Some("shipment") => {
                                add(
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
                        missing.push(format!("{line} 行仅展示前 25 项发货和退货明细。"));
                    }
                }
            }
            if cutoff.is_none() && rows(&data["rows"]).len() > 100 {
                missing.push("仅展示前 100 行可见履约记录。".into());
            }
            if purchase {
                target = Some(Target {
                    service: "psi-server".into(),
                    kind: "purchase_order".into(),
                    id: Uuid::parse_str(data["order_id"].as_str().unwrap())
                        .map_err(|_| Error::Unavailable)?,
                    org_id: org,
                });
            }
        }
        Tool::FinanceOpenItems if call.args.get("aggregate").is_some() => {
            if data["coverage"] == "complete" {
                let (label, value, unit) = analysis::finance_fact(call, payload)?;
                add(label, &value, unit, false);
                for (label, value) in analysis::finance_extreme_facts(call, payload)? {
                    add(label, &value, None, false);
                }
            }
        }
        Tool::FinanceOpenItems | Tool::FinanceAllocationTrace | Tool::FinanceDifferences => {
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
                    add(format!("差异 {index} · 状态"), &json!(status), None, false);
                    add(format!("差异 {index} · 原因"), &json!(reason), None, false);
                    if currency.is_some() {
                        add(
                            format!("差异 {index} · 预期金额"),
                            &amount(&row["expected_minor"]),
                            Some("元"),
                            false,
                        );
                        add(
                            format!("差异 {index} · 实际金额"),
                            &amount(&row["actual_minor"]),
                            Some("元"),
                            false,
                        );
                    }
                    add(
                        format!("差异 {index} · 差异编号"),
                        &row["difference_id"],
                        None,
                        false,
                    );
                    continue;
                }
                if currency.is_some() {
                    add(
                        format!("记录 {index} · 未核销"),
                        &amount(&row["unapplied_minor"]),
                        Some("元"),
                        false,
                    );
                    if call.tool == Tool::FinanceOpenItems {
                        add(
                            format!("记录 {index} · 账面已核销"),
                            &amount(&row["applied_minor"]),
                            Some("元"),
                            false,
                        );
                    } else {
                        add(
                            format!("记录 {index} · 核销金额"),
                            &amount(&row["amount_minor"]),
                            Some("元"),
                            false,
                        );
                    }
                } else if call.tool == Tool::FinanceAllocationTrace {
                    add(
                        format!("记录 {index} · 核销金额"),
                        &row["amount_minor"],
                        Some("分"),
                        false,
                    );
                }
                add(
                    format!("记录 {index} · 状态"),
                    &local_status(&row["status"]),
                    None,
                    false,
                );
                add(
                    format!("记录 {index} · 差异类型"),
                    &row["reason_code"],
                    None,
                    false,
                );
                add(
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
                add(label.into(), &json!("未找到"), None, false);
            }
            if !payload["next_cursor"].is_null()
                && !(intent == Some(Intent::Funds)
                    && matches!(
                        call.tool,
                        Tool::FinanceOpenItems | Tool::FinanceAllocationTrace
                    ))
            {
                missing.push("仅展示首批可见记录，请缩小查询范围。".into());
            }
        }
        Tool::FinanceSettlementEvidence => {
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
            add(
                "资金凭证状态".into(),
                &local_status(&payload["status"]),
                None,
                false,
            );
            if payload["simulated"] == true {
                add(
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
                add(label, &amount(&payload["amount_minor"]), Some("元"), false);
                add(
                    "凭证已核销".into(),
                    &amount(&payload["applied_minor"]),
                    Some("元"),
                    false,
                );
            }
        }
        Tool::FinanceInstructionStatus => {
            let item = payload
                .get("id")
                .or_else(|| payload.get("instruction_id"))
                .ok_or(Error::Unavailable)?;
            if *item != call.args["instruction_id"] {
                return Err(Error::Unavailable);
            }
            target = Some(Target {
                service: "finance-server".into(),
                kind: "fund_instruction".into(),
                org_id: org,
                id: Uuid::parse_str(item.as_str().ok_or(Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)?,
            });
            add(
                "财务资金指令状态".into(),
                &local_status(&payload["status"]),
                None,
                false,
            );
            if payload["currency"] == "CNY" {
                add(
                    "指令金额".into(),
                    &amount(&payload["amount_minor"]),
                    Some("元"),
                    false,
                );
                add(
                    "账面已核销".into(),
                    &amount(&payload["applied_minor"]),
                    Some("元"),
                    false,
                );
            }
            let channel = &payload["channel"];
            let refund_requested = call.args["include_refund_balance"] == true;
            if channel["simulated"] == true {
                add("渠道证据".into(), &json!("模拟回执，仅供联调"), None, false);
            } else if channel["coverage"] == "complete" && channel["simulated"] == false {
                add(
                    "渠道执行状态".into(),
                    &local_status(&channel["status"]),
                    None,
                    false,
                );
            } else if !refund_requested {
                missing.push(FINANCE_INSTRUCTION_CHANNEL_GAP.into());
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
                    if paid.checked_sub(refunded).and_then(|v| v.checked_sub(held))
                        != Some(refundable)
                    {
                        return Err(Error::Unavailable);
                    }
                    for (label, minor) in [
                        ("累计已退", refunded),
                        ("退款在途占用", held),
                        ("当前可退款余额", refundable),
                    ] {
                        add(
                            label.into(),
                            &json!(format_yuan(minor.into())),
                            Some("元"),
                            false,
                        );
                    }
                } else {
                    let reason = match channel["missing"].as_str() {
                        Some("restricted") => {
                            "当前权限无法读取原收款的渠道可退余额，已保留账面指令信息。"
                        }
                        Some("not_yet_observed") => {
                            "渠道尚未记录原收款的可退余额，已保留账面指令信息。"
                        }
                        Some("source_unavailable") => {
                            "原收款的渠道余额来源暂不可用，已保留账面指令信息。"
                        }
                        _ => "此指令暂无可核实的渠道可退余额，已保留账面指令信息。",
                    };
                    missing.push(reason.into());
                }
            }
        }
        Tool::AccountSelfStatus | Tool::AccountSubjectStatus => {
            add(
                "账号状态".into(),
                &local_status(&data["status"]),
                None,
                false,
            );
        }
        Tool::PsiSelfOrganization | Tool::FinanceSelfOrganization => {
            if payload["org_id"] != json!(org)
                || payload["active"] != true
                || data["coverage"] != "complete"
            {
                return Err(Error::Unavailable);
            }
            let roles: Vec<String> =
                serde_json::from_value(payload.get("roles").ok_or(Error::SourceMissing)?.clone())
                    .map_err(|_| Error::Unavailable)?;
            let roles = roles
                .iter()
                .map(|role| {
                    if role.is_empty()
                        || role.len() > 64
                        || !role.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                        })
                    {
                        return Err(Error::Unavailable);
                    }
                    Ok(organization_role_label(role))
                })
                .collect::<Result<BTreeSet<_>, Error>>()?;
            let label = match call.tool {
                Tool::PsiSelfOrganization => "进销存角色",
                _ => "财务角色",
            };
            let value = if roles.is_empty() {
                "未分配角色".to_owned()
            } else {
                roles.into_iter().collect::<Vec<_>>().join("、")
            };
            add(label.into(), &json!(value), None, false);
        }
        Tool::PsiMemberScope | Tool::FinanceMemberScope => {
            if payload["member_id"] != call.args["member_id"] {
                return Err(Error::Unavailable);
            }
            for value in rows(&payload["roles"]) {
                add("成员岗位".into(), value, None, false);
            }
            if let Some(enabled) = payload["enabled"].as_bool() {
                add(
                    "成员状态".into(),
                    &json!(if enabled { "有效" } else { "停用" }),
                    None,
                    false,
                );
            }
            for value in rows(&payload["warehouse_ids"]) {
                add("可见仓库".into(), value, None, false);
            }
        }
        Tool::LotTrace => {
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
                facts = recall_reason_facts(list, id, &mut missing)?;
                if !payload["next_cursor"].is_null() {
                    missing.push("仅展示首批召回记录。".into());
                }
            } else {
                let unit = data["lot"]["base_unit"].as_str();
                for row in list {
                    add(
                        "追溯记录 · 类型".into(),
                        &json!(trace_record_label(row)),
                        None,
                        false,
                    );
                    let reference = row
                        .get("doc_no")
                        .or_else(|| row.get("case_no"))
                        .unwrap_or(&Value::Null);
                    add("追溯记录 · 来源编号".into(), reference, None, false);
                    if let Ok(quantity) = inventory_quantity(&row["delta_qty"]) {
                        add("追溯记录 · 数量变化".into(), &quantity, unit, false);
                    }
                }
                if list.is_empty() && complete_last_page {
                    let label = if call.args["cursor"].is_string() {
                        "本页可见追溯记录"
                    } else {
                        "可见追溯记录"
                    };
                    add(label.into(), &json!("未找到"), None, false);
                }
                if !payload["next_cursor"].is_null() {
                    missing.push("仅展示首批追溯记录。".into());
                }
            }
        }
        Tool::PaymentOperationStatus => {
            if payload["instruction_id"] != call.args["instruction_id"]
                || payload["simulated"].as_bool().is_none()
            {
                return Err(Error::Unavailable);
            }
            if payload["simulated"] == true {
                add("渠道证据".into(), &json!("模拟回执，仅供联调"), None, false);
            } else {
                let status = payload
                    .get("effective_status")
                    .filter(|v| v.is_string())
                    .unwrap_or(&payload["status"]);
                add("渠道执行状态".into(), &local_status(status), None, false);
                if payload["currency"] == "CNY" {
                    add(
                        "渠道请求金额".into(),
                        &amount(&payload["requested_amount_minor"]),
                        Some("元"),
                        false,
                    );
                    if status == "succeeded" && timestamp(&payload["confirmed_at"]).is_some() {
                        add(
                            "渠道确认金额".into(),
                            &amount(&payload["confirmed_amount_minor"]),
                            Some("元"),
                            false,
                        );
                        add("渠道确认时间".into(), &payload["confirmed_at"], None, false);
                    }
                }
                if payload["status"] == "review" {
                    add("渠道复核".into(), &json!("待复核"), None, false);
                }
            }
        }
        Tool::PaymentRefundSummary => {
            if payload["payment_id"] != call.args["payment_id"]
                || payload["simulated"].as_bool().is_none()
            {
                return Err(Error::Unavailable);
            }
            if payload["simulated"] == true {
                add("退款依据".into(), &json!("模拟回执，仅供联调"), None, false);
            } else {
                let currency = payload["currency"]
                    .as_str()
                    .filter(|code| {
                        code.len() == 3 && code.bytes().all(|ch| ch.is_ascii_uppercase())
                    })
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
                            add(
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
                            page_held =
                                page_held.checked_add(requested).ok_or(Error::Unavailable)?;
                            None
                        }
                        Some("failed") => None,
                        _ => return Err(Error::Unavailable),
                    };
                    if index < 25 {
                        let n = index + 1;
                        add(
                            format!("退款 {n} · 渠道状态"),
                            &local_status(status),
                            None,
                            false,
                        );
                        if currency == "CNY"
                            && let Some(confirmed) = confirmed
                        {
                            add(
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
                    missing.push("仅展示首批退款记录。".into());
                }
            }
        }
        Tool::PaymentStatementDifferences => {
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
                add("渠道账单".into(), &json!("模拟回执，仅供联调"), None, false);
            } else {
                if payload["revision_id"].is_null() {
                    missing.push("渠道账单尚未生成有效版本。".into());
                } else {
                    add("渠道账单日".into(), &payload["statement_date"], None, false);
                    add("渠道账单版本".into(), &payload["revision_id"], None, false);
                    for (index, row) in rows(&payload["items"]).iter().take(25).enumerate() {
                        let n = index + 1;
                        add(format!("差异 {n} · 原因"), &row["reason_code"], None, false);
                        add(
                            format!("差异 {n} · 处置状态"),
                            &local_status(&row["status"]),
                            None,
                            false,
                        );
                        if row["currency"] == "CNY" {
                            add(
                                format!("差异 {n} · 账面金额"),
                                &amount(&row["expected_minor"]),
                                Some("元"),
                                false,
                            );
                            add(
                                format!("差异 {n} · 渠道金额"),
                                &amount(&row["actual_minor"]),
                                Some("元"),
                                false,
                            );
                        }
                    }
                }
                if !payload["next_cursor"].is_null() {
                    missing.push("仅展示首批渠道账单差异。".into());
                }
            }
        }
        Tool::InventoryEvidencePage
        | Tool::InventoryCatalogueMatch
        | Tool::PurchaseOrderCandidates => return Err(Error::Invalid),
    }
    if facts.is_empty()
        && missing.is_empty()
        && !(call.tool == Tool::OrderFulfillment && cutoff.is_some())
    {
        missing.push("来源未返回可核实的事实。".into());
    }
    let consistency = snapshot
        .is_none()
        .then(|| observation_digest(call.tool, data, &facts, false));
    let evidence = Evidence {
        id,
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
        window: window_for_evidence,
        cutoff,
        period_role: None,
        warehouses,
        warehouse_scope,
        warehouse_labels,
        target,
        consistency,
        has_more_finance_rows: call
            .tool
            .has_finance_pages()
            .then(|| payload["next_cursor"].is_string()),
    };
    Ok((evidence, facts, missing))
}

fn finance_open_row_matches(call: &Call, row: &Value) -> bool {
    row["book"] == call.args["book"]
        && ["direction", "posting_id", "partner_id", "currency"]
            .into_iter()
            .all(|key| call.args.get(key).is_none_or(|value| *value == row[key]))
        && call.args["outstanding"].as_bool().is_none_or(|required| {
            scalar(&row["unapplied_minor"])
                .and_then(|value| value.parse::<i128>().ok())
                .is_some_and(|amount| (amount > 0) == required)
        })
}

fn local_status(value: &Value) -> Value {
    json!(match value.as_str() {
        Some("active") => "有效",
        Some("disabled" | "inactive") => "停用",
        Some("locked") => "锁定",
        Some("draft") => "草稿",
        Some("submitted" | "accepted") => "已受理",
        Some("processing") => "处理中",
        Some("unknown") => "渠道结果未知",
        Some("review") => "待复核",
        Some("approved") => "已批准",
        Some("succeeded" | "success") => "已确认成功",
        Some("failed") => "执行失败",
        Some("cancelled") => "已取消",
        Some("rejected") => "已拒绝",
        Some("open") => "未结清",
        Some("closed") => "已关闭",
        Some("reversed") => "已冲销",
        Some("posted") => "已过账",
        Some("confirmed") => "已确认",
        Some("pending") => "待处理",
        Some(_) => "待核对",
        None => return Value::Null,
    })
}

fn trace_record_label(row: &Value) -> &'static str {
    match row["kind"].as_str() {
        Some("balance") => "库存余额",
        Some("movement") => match row["doc_kind"].as_str() {
            Some("opening") => "期初入库",
            Some("receipt") => "采购收货",
            Some("shipment") => "销售出库",
            Some("sales_return") => "销售退货",
            Some("purchase_return") => "采购退供",
            Some("loss") => "报损",
            Some("other_issue") => "其他出库",
            Some("quality_change") => "质态变更",
            Some("transfer_dispatch") => "调拨发出",
            Some("transfer_receive") => "调拨签收",
            Some("transfer_back") => "调拨退回",
            Some("count_adjust") => "盘点调整",
            Some("reversal") => "冲销",
            _ => "库存流水",
        },
        Some("reservation") => "订单预留",
        Some("shipment") => "销售发货",
        Some("disposition") => "召回处置",
        Some("in_transit") => "调拨在途",
        Some("transit_loss") => "在途报损",
        Some("recall") => "批次召回",
        Some("notice") => "通知记录",
        _ => "其他追溯记录",
    }
}

fn recall_reason_facts(
    rows: &[Value],
    evidence_id: Uuid,
    missing: &mut Vec<String>,
) -> Result<Vec<Fact>, Error> {
    if rows.is_empty() {
        missing.push("当前可见范围内没有召回单，无法核实召回原因。".into());
    }
    let mut facts = Vec::with_capacity(rows.len());
    for row in rows {
        if row["kind"] != "recall" {
            return Err(Error::Unavailable);
        }
        let case_no = scalar(&row["case_no"]).ok_or(Error::Unavailable)?;
        let status = match row["status"].as_str() {
            Some("active" | "closed") if row["released_at"].is_string() => "已解禁",
            Some("active") => "召回生效",
            Some("closed") => "已结案，待解禁",
            _ => return Err(Error::Unavailable),
        };
        let reason = row["reason"].as_str().ok_or(Error::Unavailable)?;
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        if reason.is_empty() {
            missing.push(format!("召回单 {case_no} 未登记原因。"));
            continue;
        }
        if row["reason_truncated"] == true {
            missing.push(format!("召回单 {case_no} 的原因仅显示前 2000 字。"));
        }
        facts.push(Fact {
            label: format!("召回原因 · {case_no}（{status}）"),
            value: reason,
            unit: None,
            evidence_id,
            cost: false,
            dependencies: vec![],
        });
    }
    Ok(facts)
}

fn amount(value: &Value) -> Value {
    let Some(value) = scalar(value).and_then(|v| v.parse::<i128>().ok()) else {
        return Value::Null;
    };
    json!(format_yuan(value))
}

fn refund_minor(value: &Value) -> Result<i64, Error> {
    scalar(value)
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|minor| *minor >= 0)
        .ok_or(Error::Unavailable)
}

pub(crate) fn normalize_quoted_amount(text: &str, quote: &str) -> Option<String> {
    let quote = quote.trim();
    let part_of_number = |ch: char| ch.is_ascii_digit() || matches!(ch, '.' | ',');
    if quote.is_empty()
        || quote.len() > 27
        || !text.match_indices(quote).any(|(offset, matched)| {
            !text[..offset]
                .chars()
                .next_back()
                .is_some_and(part_of_number)
                && !text[offset + matched.len()..]
                    .chars()
                    .next()
                    .is_some_and(part_of_number)
        })
    {
        return None;
    }
    let (whole, fraction) = quote.split_once('.').unwrap_or((quote, "0"));
    if whole.is_empty()
        || !whole
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b',')
        || !(1..=2).contains(&fraction.len())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.replace(',', "").parse::<i128>().ok()?;
    let subunit = fraction.parse::<i128>().ok()? * if fraction.len() == 1 { 10 } else { 1 };
    Some(format_yuan(whole.checked_mul(100)?.checked_add(subunit)?))
}

pub(crate) fn format_yuan(value: i128) -> String {
    let absolute = value.unsigned_abs();
    format!(
        "{}{}.{:02}",
        if value < 0 { "-" } else { "" },
        absolute / 100,
        absolute % 100
    )
}

fn inventory_amount(value: &Value) -> Result<Value, Error> {
    let amount = amount(value);
    if value.is_string() && !amount.is_null() {
        Ok(amount)
    } else {
        Err(Error::Unavailable)
    }
}

fn inventory_quantity(value: &Value) -> Result<Value, Error> {
    let text = value.as_str().ok_or(Error::Unavailable)?;
    let (sign, number) = text.strip_prefix('-').map_or(("", text), |v| ("-", v));
    let (whole, fraction) = number
        .split_once('.')
        .map_or((number, None), |(a, b)| (a, Some(b)));
    if whole.is_empty()
        || whole.len() > 32
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.is_some_and(|frac| {
            frac.is_empty() || frac.len() > 6 || !frac.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err(Error::Unavailable);
    }
    let fraction = fraction.unwrap_or_default().trim_end_matches('0');
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let sign = if whole == "0" && fraction.is_empty() {
        ""
    } else {
        sign
    };
    Ok(if fraction.is_empty() {
        json!(format!("{sign}{whole}"))
    } else {
        json!(format!("{sign}{whole}.{fraction}"))
    })
}

pub fn finance_evidence_fields(tool: Tool) -> Option<&'static [&'static str]> {
    let fields: &[&str] = match tool {
        Tool::FinanceOpenItems => &[
            "item_id",
            "posting_id",
            "line_id",
            "order_line_id",
            "entry_type",
            "direction",
            "currency",
            "original_item_id",
            "original_minor",
            "applied_minor",
            "unapplied_minor",
        ],
        Tool::FinanceAllocationTrace => &[
            "allocation_id",
            "debit",
            "credit",
            "direction",
            "reverses_allocation_id",
            "amount_minor",
            "currency",
        ],
        Tool::FinanceSettlementEvidence => &[
            "settlement_id",
            "instruction_id",
            "direction",
            "simulated",
            "status",
            "book",
            "source",
            "currency",
            "amount_minor",
            "applied_minor",
            "reversal_of",
        ],
        _ => return None,
    };
    Some(fields)
}

fn observation_digest(tool: Tool, data: &Value, facts: &[Fact], legacy: bool) -> String {
    let payload = data.get("data").unwrap_or(data);
    let keys: &[&str] = match (tool, payload.get("as_of").is_some()) {
        (Tool::OrderFulfillment, true) => &["line_id", "postings", "ordered_qty"],
        (Tool::OrderFulfillment, false) => &["line_id", "postings", "closed_qty", "remaining_qty"],
        _ => finance_evidence_fields(tool).unwrap_or_default(),
    };
    let checks: Vec<_> = if keys.is_empty() {
        vec![]
    } else {
        let list = payload
            .get("rows")
            .or_else(|| payload.get("items"))
            .and_then(Value::as_array);
        list.map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(payload))
            .iter()
            .map(|row| keys.iter().map(|key| &row[*key]).collect::<Vec<_>>())
            .collect()
    };
    let values: Vec<_> = facts
        .iter()
        .map(|f| (&f.label, &f.value, &f.unit, f.cost))
        .collect();
    if tool == Tool::FinanceOpenItems && payload.get("summary").is_some() {
        let encoded = serde_json::to_vec(&(values, &data["coverage"], &payload["summary"]))
            .expect("serializable aggregate");
        return crate::auth::fingerprint(encoded);
    }
    let proof_fields: &[&str] = match tool {
        Tool::FinanceInstructionStatus => &[
            "id",
            "instruction_id",
            "settlement_id",
            "operation_id",
            "partner_id",
            "kind",
            "status",
            "currency",
            "amount_minor",
        ],
        Tool::PaymentOperationStatus => &[
            "instruction_id",
            "operation_id",
            "kind",
            "simulated",
            "status",
            "effective_status",
            "currency",
            "confirmed_amount_minor",
            "confirmed_at",
        ],
        _ => &[],
    };
    if !legacy && !proof_fields.is_empty() {
        let proof: Vec<_> = proof_fields.iter().map(|key| &payload[*key]).collect();
        let encoded =
            serde_json::to_vec(&(values, &data["coverage"], proof)).expect("serializable facts");
        return format!("v2:{}", crate::auth::fingerprint(encoded));
    }
    let encoded = if keys.is_empty() {
        serde_json::to_vec(&values)
    } else {
        serde_json::to_vec(&(values, checks))
    };
    crate::auth::fingerprint(encoded.expect("serializable facts"))
}

fn same_ids(expected: &Value, observed: &Value) -> bool {
    let ids = |v: &Value| serde_json::from_value::<BTreeSet<Uuid>>(v.clone()).ok();
    ids(expected).is_some_and(|a| Some(a) == ids(observed))
}

pub fn inventory_matches(
    data: &Value,
    window: &Window,
    snapshot: Uuid,
    warehouses: &[Uuid],
) -> bool {
    data["source"] == "psi-server"
        && data["evidence_ref"] == json!(snapshot)
        && data["time_basis"] == "posting.posted_at"
        && data["timezone"] == json!(window.timezone)
        && data["scope"]["loss_basis"] == "net_posted_loss"
        && timestamp(&data["start_inclusive"]) == Some(window.start_inclusive)
        && timestamp(&data["as_of_exclusive"]) == Some(window.end_exclusive)
        && same_ids(&data["warehouse_ids"], &json!(warehouses))
}

pub fn source_gap(tool: Tool, error: &Error) -> String {
    let source = match tool {
        Tool::PsiSelfOrganization => "当前企业的进销存角色",
        Tool::FinanceSelfOrganization => "当前企业的财务角色",
        _ => match tool.source() {
            "psi-server" => "进销存",
            "finance-server" => "财务",
            "account-server" => "账号",
            _ => "支付渠道",
        },
    };
    let cause = match error {
        Error::Hidden | Error::Forbidden | Error::WarehouseScopeUnavailable => {
            "当前权限下未能读取所需范围"
        }
        Error::Gone("CURSOR_EXPIRED") => "原分页暂无法核对，请重新查询",
        Error::Gone(_) => "原快照已过期，请重新查询",
        Error::SourceMissing => "来源尚未接入",
        Error::HistoryNotCovered => "暂无指定截止点的可核验快照",
        Error::HistoryPending => "历史账目尚未处理到指定截止点，请稍后重试",
        Error::Budget => "运行预算已用尽",
        _ => "来源暂不可用或结果无法核验",
    };
    format!("{source} · {cause}")
}

fn organization_role_label(role: &str) -> &str {
    match role {
        "enterprise_admin" => "企业管理员",
        "purchaser" => "采购员",
        "salesperson" => "销售员",
        "warehouse_operator" => "仓管员",
        "warehouse_supervisor" => "仓储主管",
        "quality_inspector" => "质检员",
        "quality_supervisor" => "质控主管",
        "admin" => "财务管理员",
        "cashier" => "出纳",
        "approver" => "审批人",
        "allocator" => "核销员",
        "viewer" => "查看员",
        "reconciler" => "对账员",
        role => role,
    }
}

fn specification(value: &Value) -> Option<&str> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.chars().count() <= 160 && !text.chars().any(char::is_control))
        .then_some(text)
}

pub fn catalogue_candidates(call: &Call, data: &Value) -> Result<Vec<Candidate>, Error> {
    if data["source"] != "psi-server"
        || timestamp(&data["read_at"]).is_none()
        || !matches!(data["coverage"].as_str(), Some("complete" | "partial"))
    {
        return Err(Error::Unavailable);
    }
    let items = data["items"]
        .as_array()
        .filter(|items| items.len() <= 10)
        .ok_or(Error::Unavailable)?;
    if call.tool == Tool::PurchaseOrderCandidates {
        if data["doc_no"] != call.args["doc_no"] {
            return Err(Error::Unavailable);
        }
        return items
            .iter()
            .map(|row| {
                let id: Uuid =
                    serde_json::from_value(row["id"].clone()).map_err(|_| Error::Unavailable)?;
                let code = specification(&row["doc_no"])
                    .filter(|value| Some(*value) == row["doc_no"].as_str())
                    .ok_or(Error::Unavailable)?;
                if !call.args["doc_no"].is_null() && call.args["doc_no"] != code {
                    return Err(Error::Unavailable);
                }
                let date: chrono::NaiveDate = serde_json::from_value(row["business_date"].clone())
                    .map_err(|_| Error::Unavailable)?;
                Ok(Candidate {
                    label: format!("{code} · {date}"),
                    text: format!("选 {code}"),
                    context: Filters {
                        reference: Some(Reference {
                            kind: ReferenceKind::PurchaseOrder,
                            id,
                        }),
                        ..Filters::default()
                    },
                    specification: None,
                    code: Some(code.to_owned()),
                })
            })
            .collect();
    }
    if call.tool != Tool::InventoryCatalogueMatch
        || data["kind"] != call.args["kind"]
        || data["query"] != call.args["query"]
    {
        return Err(Error::Unavailable);
    }
    items
        .iter()
        .map(|row| {
            let id: Uuid =
                serde_json::from_value(row["id"].clone()).map_err(|_| Error::Unavailable)?;
            let name = scalar(&row["name"]).ok_or(Error::Unavailable)?;
            let code = scalar(&row["code"]).ok_or(Error::Unavailable)?;
            let mut context = Filters::default();
            if data["kind"] == "warehouse" {
                context.warehouse_ids.push(id);
            } else {
                context.sku_ids.push(id);
            }
            Ok(Candidate {
                label: format!("{name} · {code}"),
                text: "按已选范围继续".into(),
                context,
                specification: specification(&row["specification"]).map(str::to_owned),
                code: Some(code),
            })
        })
        .collect()
}

pub fn unique_catalogue_match(data: &Value) -> Option<usize> {
    if data["coverage"] != "complete" {
        return None;
    }
    let query = data["query"].as_str()?.to_lowercase();
    let mut exact = data["items"]
        .as_array()?
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            [&row["name"], &row["code"]]
                .into_iter()
                .any(|field| field.as_str().is_some_and(|v| v.to_lowercase() == query))
        });
    let (first, _) = exact.next()?;
    exact.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_schemas_publish_the_runtime_enum_and_uuid_constraints() {
        for tool in Tool::ALL {
            assert_eq!(Tool::by_name(tool.name()), Some(tool));
        }
        let tool = Tool::InventoryLossRanking;
        let schema = tool.schema();
        let fields = &schema["inputSchema"]["properties"];
        assert_eq!(fields["rank_by"]["enum"], json!(["cost", "quantity"]));
        assert_eq!(fields["evidence_ref"]["format"], "uuid");
        assert!(
            tool.validate(&json!({"evidence_ref":Uuid::new_v4(),"rank_by":"cost"}))
                .is_ok()
        );
        assert!(matches!(
            tool.validate(&json!({"evidence_ref":Uuid::new_v4(),"rank_by":"amount"})),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            tool.validate(&json!({"evidence_ref":"snapshot","rank_by":"cost"})),
            Err(Error::Invalid)
        ));
    }

    fn window_plan(text: &str, previous: Option<&Plan>, context: Filters) -> Plan {
        let received = "2026-11-22T15:59:00Z".parse().unwrap();
        plan(
            &inventory_scope_input(
                &Input {
                    text: text.into(),
                    timezone: None,
                    context,
                    reply_to_run_id: None,
                    resume_from_run_id: None,
                    start_new_task: false,
                },
                true,
            ),
            previous,
            None,
            Calendar {
                received_at: received,
                timezone: chrono_tz::Asia::Shanghai,
                week: Weekday::Mon,
                turn: 1,
                revision: 1,
                previous_accounting_period: None,
            },
            None,
        )
    }

    #[test]
    fn model_recall_intent_reads_the_recorded_reason_instead_of_trace_rows() {
        let lot = Uuid::new_v4();
        let warehouse = Uuid::new_v4();
        let input = Input {
            text: "这批货当初因何被通知追回？".into(),
            timezone: None,
            context: Filters {
                reference: Some(Reference {
                    kind: ReferenceKind::Lot,
                    id: lot,
                }),
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
            reply_to_run_id: None,
            resume_from_run_id: None,
            start_new_task: false,
        };
        let plan = plan(
            &input,
            None,
            Some(Intent::RecallReason),
            Calendar {
                received_at: "2026-11-22T15:59:00Z".parse().unwrap(),
                timezone: chrono_tz::Asia::Shanghai,
                week: Weekday::Mon,
                turn: 1,
                revision: 1,
                previous_accounting_period: None,
            },
            None,
        );
        let call = &plan.calls[0];
        assert_eq!(call.tool, Tool::LotTrace);
        assert_eq!(
            call.args,
            json!({"lot_id":lot,"limit":25,"warehouse_ids":[warehouse],"recall_only":true})
        );
        let mut data = json!({
            "source":"psi-server","coverage":"complete","read_at":"2026-11-22T15:59:00Z",
            "lot":{"lot_id":lot,"base_unit":"件"},"warehouse_ids":[warehouse],"trace_kind":"recall",
            "items":[{"kind":"recall","case_no":"QA-RC","status":"active","reason":"抽查发现标签有误"}]
        });
        let org = Uuid::new_v4();
        let (evidence, facts, gaps) = check_result(call, &data, None, org, plan.intent).unwrap();
        let answer = Answer::render(facts, &[evidence], gaps);
        assert_eq!(
            answer.text,
            "召回原因 · QA-RC（召回生效）：抽查发现标签有误"
        );
        data["items"] = json!([]);
        let (_, facts, gaps) = check_result(call, &data, None, org, plan.intent).unwrap();
        assert!(facts.is_empty() && gaps[0].contains("无法核实召回原因"));
        data["trace_kind"] = Value::Null;
        assert!(check_result(call, &data, None, org, plan.intent).is_err());
    }

    #[test]
    fn model_info_and_unrecognized_reference_do_not_plan_business_reads() {
        let identity = Plan::assistant_identity();
        assert!(
            identity
                .clarification
                .as_deref()
                .unwrap()
                .starts_with("我是经营助手，能帮助您")
        );
        for plan in [identity, Plan::unclear_reference_question()] {
            assert!(plan.intent.is_none());
            assert!(plan.calls.is_empty());
            assert!(plan.filters.reference.is_none());
        }
    }

    #[test]
    fn query_guidance_reports_only_verified_permissions_and_does_not_run_queries() {
        let scope = Plan::available_queries(
            &[Tool::InventoryPeriodSummary, Tool::AccountSelfStatus],
            Some(false),
            true,
        );
        let text = scope.clarification.as_deref().unwrap();
        assert!(text.contains("库存与报损数量") && text.contains("本人账号状态"));
        assert!(text.contains("库存成本和报损金额当前不可见") && text.contains("部分业务服务"));
        assert!(!text.contains("应收") && !text.contains("订单履约"));
        let dimensions = Plan::result_dimensions(Some(Intent::Inventory));
        assert!(
            dimensions
                .clarification
                .as_deref()
                .unwrap()
                .contains("按仓库拆开")
        );
        for plan in [scope, dimensions] {
            assert!(plan.calls.is_empty());
            assert!(!plan.uses_previous);
            assert!(plan.window.is_none());
        }
    }

    #[test]
    fn verifies_purchase_and_own_account_regardless_of_question_order() {
        let id = Uuid::new_v4();
        let context = Filters {
            reference: Some(Reference {
                kind: ReferenceKind::PurchaseOrder,
                id,
            }),
            ..Default::default()
        };
        for text in [
            "请分别核对这张采购单已收货多少、采购款是否已付清，以及我本人的账号目前是否有效。",
            "请先确认我本人的账号目前是否有效。再分别核对这张采购单已经收货多少、采购款是否已经付清。",
        ] {
            let plan = window_plan(text, None, context.clone());
            assert!(plan.clarification.is_none());
            assert_eq!(plan.intent, Some(Intent::Funds));
            assert_eq!(plan.calls[0].tool, Tool::OrderFulfillment);
            assert_eq!(plan.calls[0].args["order_id"], json!(id));
            assert_eq!(plan.calls[1].tool, Tool::AccountSelfStatus);
        }
        let plan = window_plan(
            "这张采购单的应付和付款状态如何？退供的供应商返款是否到账？",
            None,
            context,
        );
        assert_eq!(plan.calls[0].tool, Tool::OrderFulfillment);
    }

    #[test]
    fn available_stock_questions_do_not_return_physical_stock_as_available() {
        for text in [
            "现在可用库存是多少？请扣除已预留、待检、隔离和召回冻结的数量。",
            "一号仓现在可配库存是多少？",
            "这批茶饮还有多少可供调动吗？",
        ] {
            let plan = window_plan(text, None, Filters::default());
            assert!(plan.calls.is_empty());
            assert!(plan.clarification.unwrap().contains("查看「可配」列"));
        }
        let physical = window_plan("今天实物库存是多少？", None, Filters::default());
        assert_ne!(
            physical.clarification.as_deref(),
            Some(
                "当前对话来源无法核实可配量。请打开「库存余额」，选择对应仓库和商品，查看「可配」列。"
            )
        );
    }

    #[test]
    fn changing_only_the_period_keeps_the_previous_verified_stock_scope() {
        let warehouse = Uuid::new_v4();
        let sku = Uuid::new_v4();
        let previous = window_plan(
            "上周库存是多少？",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                sku_ids: vec![sku],
                ..Default::default()
            },
        );
        let changed = window_plan("改看本月库存", Some(&previous), Filters::default());
        assert!(changed.lookup.is_none() && changed.clarification.is_none());
        assert_eq!(changed.calls[0].args["warehouse_ids"], json!([warehouse]));
        assert_eq!(changed.calls[0].args["sku_ids"], json!([sku]));
        assert_ne!(
            changed.calls[0].args["start"],
            previous.calls[0].args["start"]
        );
    }

    #[test]
    fn provenance_records_the_selected_source_even_for_equal_values() {
        let warehouse = Uuid::new_v4();
        let product = Uuid::new_v4();
        let base = Uuid::new_v4();
        let original = window_plan(
            "上周库存和报损，按仓库拆开",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                sku_ids: vec![product],
                ..Default::default()
            },
        );
        let mut next = window_plan(
            "继续，取消商品筛选",
            Some(&original),
            Filters {
                warehouse_ids: vec![warehouse],
                ..Default::default()
            },
        );
        next.bind_task(Uuid::new_v4(), Some((base, &original)));
        let inherited = Source::Inherited { run_id: Some(base) };
        assert_eq!(next.condition_sources[&Condition::Intent], inherited);
        assert_eq!(next.condition_sources[&Condition::Window], inherited);
        assert_eq!(next.condition_sources[&Condition::Grouping], inherited);
        assert_eq!(
            next.condition_sources[&Condition::Warehouse],
            Source::Message
        );
        assert_eq!(next.condition_sources[&Condition::Product], Source::Message);
        assert!(next.filters.clear_sku_filter);

        let fresh = window_plan("库存", None, Filters::default());
        assert_eq!(fresh.condition_sources[&Condition::Window], Source::Default);
        assert_eq!(
            fresh.condition_sources[&Condition::Warehouse],
            Source::Default
        );
        assert_eq!(
            fresh.condition_sources[&Condition::Product],
            Source::Default
        );
    }

    #[test]
    fn starting_a_task_uses_the_new_question_context_and_personal_default() {
        let previous_warehouse = Uuid::new_v4();
        let preferred_warehouse = Uuid::new_v4();
        let product = Uuid::new_v4();
        let previous = window_plan(
            "上周的库存，按仓库拆开",
            None,
            Filters {
                warehouse_ids: vec![previous_warehouse],
                sku_ids: vec![product],
                ..Default::default()
            },
        );
        let calendar = Calendar {
            received_at: "2026-11-28T08:00:00Z".parse().unwrap(),
            timezone: chrono_tz::Asia::Shanghai,
            week: Weekday::Mon,
            turn: 2,
            revision: 1,
            previous_accounting_period: None,
        };
        let mut input = Input {
            text: new_task_question("请另查今天的库存").unwrap().into(),
            timezone: None,
            context: Filters::default(),
            reply_to_run_id: None,
            resume_from_run_id: None,
            start_new_task: true,
        };
        let fresh = plan(
            &input,
            Some(&previous),
            None,
            calendar,
            Some(preferred_warehouse),
        );
        assert!(!fresh.uses_previous);
        assert_eq!(
            fresh.calls[0].args["warehouse_ids"],
            json!([preferred_warehouse])
        );
        assert!(fresh.calls[0].args.get("sku_ids").is_none());
        assert!(fresh.calls[0].args.get("group_by").is_none());
        assert_eq!(fresh.window.unwrap().end_exclusive, calendar.received_at);

        input.start_new_task = false;
        let later = plan(
            &input,
            Some(&previous),
            None,
            calendar,
            Some(preferred_warehouse),
        );
        assert!(later.uses_previous);
        assert_eq!(
            later.calls[0].args["warehouse_ids"],
            json!([previous_warehouse])
        );
        assert_eq!(later.calls[0].args["sku_ids"], json!([product]));
        assert_eq!(later.calls[0].args["group_by"], "warehouse");
        assert_eq!(
            new_task_question("换个问题：一笔采购订单"),
            Some("一笔采购订单")
        );
        assert_eq!(new_task_question("查商品「另查」的库存"), None);
    }

    #[test]
    fn inventory_followup_clears_scope_and_replaces_only_the_warehouse() {
        let warehouse = Uuid::new_v4();
        let product = Uuid::new_v4();
        let prior = window_plan(
            "上周库存和报损",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                sku_ids: vec![product],
                ..Default::default()
            },
        );
        let switched = window_plan("换成 B 仓，取消商品筛选", Some(&prior), Filters::default());
        assert_eq!(switched.window, prior.window);
        assert_eq!(
            switched.lookup.as_ref().unwrap().args,
            json!({"kind":"warehouse","query":"B"})
        );
        assert!(switched.filters.sku_ids.is_empty() && switched.filters.clear_sku_filter);

        let cleared = window_plan("取消仓库筛选", Some(&prior), Filters::default());
        assert!(cleared.filters.warehouse_ids.is_empty() && cleared.filters.clear_warehouse_filter);
        assert_eq!(cleared.filters.sku_ids, vec![product]);
        let continued = plan(
            &Input {
                text: "继续".into(),
                timezone: None,
                context: Filters::default(),
                reply_to_run_id: None,
                resume_from_run_id: None,
                start_new_task: false,
            },
            Some(&cleared),
            None,
            Calendar {
                received_at: "2026-11-23T08:00:00Z".parse().unwrap(),
                timezone: chrono_tz::Asia::Shanghai,
                week: Weekday::Mon,
                turn: 2,
                revision: 1,
                previous_accounting_period: None,
            },
            Some(warehouse),
        );
        assert_eq!(continued.window, prior.window);
        assert!(continued.filters.clear_warehouse_filter);
        assert!(continued.calls[0].args.get("warehouse_ids").is_none());
        assert_eq!(continued.calls[0].args["sku_ids"], json!([product]));

        let quoted = inventory_scope_input(
            &Input {
                text: "报损备注「甲，取消商品筛选，按仓库拆开，乙」".into(),
                timezone: None,
                context: Filters::default(),
                reply_to_run_id: None,
                resume_from_run_id: None,
                start_new_task: false,
            },
            true,
        );
        assert!(!quoted.context.clears_scope());
        assert!(quoted.context.inventory_grouping.is_none());
    }

    #[test]
    fn inventory_history_reuses_pinned_period_and_rebinds_an_explicit_time() {
        let warehouse = Uuid::new_v4();
        let prior = window_plan(
            "比较上周和本周的净报损",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                ..Default::default()
            },
        );
        let calendar = Calendar {
            received_at: "2026-11-28T08:00:00Z".parse().unwrap(),
            timezone: chrono_tz::Asia::Shanghai,
            week: Weekday::Mon,
            turn: 4,
            revision: 1,
            previous_accounting_period: None,
        };
        let mut input = Input {
            text: "沿用这一轮查询".into(),
            timezone: None,
            context: Filters::default(),
            reply_to_run_id: None,
            resume_from_run_id: Some(Uuid::new_v4()),
            start_new_task: false,
        };
        let resumed = plan(&input, Some(&prior), None, calendar, None);
        assert_eq!(
            (resumed.window, resumed.comparison),
            (prior.window.clone(), prior.comparison.clone())
        );
        assert_eq!(resumed.filters.warehouse_ids, vec![warehouse]);
        assert_eq!(resumed.calls.len(), 2);

        input.text = "改成今天".into();
        let changed = plan(&input, Some(&prior), None, calendar, None);
        assert_eq!(changed.window.unwrap().end_exclusive, calendar.received_at);
        assert!(changed.comparison.is_none());
        assert_eq!(changed.calls.len(), 1);
    }

    #[test]
    fn warehouse_breakdown_keeps_the_period_and_scope_and_checks_each_group() {
        let warehouses = vec![Uuid::new_v4(), Uuid::new_v4()];
        let sku = Uuid::new_v4();
        let org = Uuid::new_v4();
        let prior = window_plan(
            "上周库存和报损",
            None,
            Filters {
                warehouse_ids: warehouses.clone(),
                sku_ids: vec![sku],
                ..Default::default()
            },
        );
        let grouped = window_plan("再按仓库拆开看看", Some(&prior), Filters::default());
        let call = &grouped.calls[0];
        assert_eq!(grouped.window, prior.window);
        assert_eq!(
            call.args["warehouse_ids"],
            prior.calls[0].args["warehouse_ids"]
        );
        assert_eq!(call.args["sku_ids"], prior.calls[0].args["sku_ids"]);
        assert_eq!(call.args["group_by"], "warehouse");
        let continued = window_plan("继续", Some(&grouped), Filters::default());
        assert_eq!(continued.calls[0].args, call.args);
        let total = window_plan("看合计", Some(&grouped), Filters::default());
        assert_eq!(total.calls[0].args, prior.calls[0].args);

        let row = |warehouse, code, qty| {
            json!({
                "warehouse_id":warehouse,"warehouse_name":"中心仓","warehouse_code":code,
                "sku_id":sku,"sku_name":"示例商品","base_unit":"件","closing_qty":qty,"loss_qty":"0"
            })
        };
        let mut response = json!({
            "source":"psi-server","coverage":"complete","evidence_ref":Uuid::new_v4(),
            "read_at":"2026-11-26T02:00:00Z","covered_until":call.args["end"],"warehouse_ids":warehouses,
            "scope":{"loss_basis":"net_posted_loss","coverage":"selected_warehouses","group_by":"warehouse","sku_ids":[sku]},
            "time_basis":"posting.posted_at","timezone":"Asia/Shanghai","start_inclusive":call.args["start"],
            "as_of_exclusive":call.args["end"],"cost_visible":false,
            "rows":[row(warehouses[0],"MAIN","14"),row(warehouses[1],"ALT","0")]
        });
        let check =
            |data: &Value| check_result(call, data, grouped.window.as_ref(), org, grouped.intent);
        let (evidence, facts, missing) = check(&response).unwrap();
        assert_eq!(evidence.public()["group_by"], "warehouse");
        assert!(facts.iter().all(|fact| !fact.cost));
        assert_eq!(facts[0].label, "中心仓（MAIN） · 示例商品 · 期末库存");
        assert_eq!(facts[2].label, "中心仓（ALT） · 示例商品 · 期末库存");
        assert_eq!(facts[2].value, "0");
        assert!(
            Answer::render(facts, &[evidence], missing)
                .text
                .contains("按仓库列示")
        );
        response["rows"][1]["warehouse_id"] = json!(warehouses[0]);
        assert!(check(&response).is_err());
        response["rows"][1]["warehouse_id"] = json!(Uuid::new_v4());
        assert!(check(&response).is_err());
        response["rows"].as_array_mut().unwrap().pop();
        assert!(check(&response).is_err());
    }

    #[test]
    fn purchase_choice_preserves_original_cutoff_and_requires_the_offered_reference() {
        let input = |text: &str| Input {
            text: text.into(),
            timezone: None,
            context: Filters::default(),
            reply_to_run_id: None,
            resume_from_run_id: None,
            start_new_task: false,
        };
        let calendar = Calendar {
            received_at: "2026-11-28T08:00:00Z".parse().unwrap(),
            timezone: chrono_tz::Asia::Shanghai,
            week: Weekday::Mon,
            turn: 11,
            revision: 3,
            previous_accounting_period: None,
        };
        let original = input("截至昨天这笔采购款付清了吗？");
        let mut pending = plan(&original, None, None, calendar, None);
        pending.offer_purchase_candidates(&original, calendar);
        assert!(pending.calls.is_empty() && pending.clarification.is_none());
        let id = Uuid::new_v4();
        let received = json!({"source":"psi-server","doc_no":null,"read_at":calendar.received_at,"coverage":"complete",
            "items":[{"id":id,"doc_no":"PO-2026-11-01","business_date":"2026-11-01"}]});
        let candidates = catalogue_candidates(pending.lookup.as_ref().unwrap(), &received).unwrap();
        let mut injected = input("选 PO-2026-11-01");
        injected.reply_to_run_id = Some(Uuid::new_v4());
        injected.context.reference = Some(Reference {
            kind: ReferenceKind::PurchaseOrder,
            id: Uuid::new_v4(),
        });
        let unconfirmed = pending.resume_catalogue(&injected, &candidates).unwrap();
        assert!(matches!(
            unconfirmed.catalogue_confirmation,
            Some(CatalogueConfirmation::SelectAgain)
        ));
        let mut selected = pending
            .resume_catalogue(&input("PO-2026-11-01"), &candidates)
            .unwrap();
        selected.apply_catalogue_choice(&input("PO-2026-11-01"), candidates[0].context.clone());
        assert_eq!(
            selected.calls[0].args,
            json!({"order_kind":"purchase","order_id":id,
            "as_of":pending.window.as_ref().unwrap().end_exclusive})
        );
        assert_eq!(selected.window, pending.window);
        let named = input("采购单 PO-2026-11-01 付清了吗？");
        let mut current = plan(&named, None, None, calendar, None);
        current.offer_purchase_candidates(&named, calendar);
        assert_eq!(
            current.lookup.unwrap().args,
            json!({"doc_no":"PO-2026-11-01"})
        );
        assert!(current.window.is_none());
    }

    #[test]
    fn payment_requests_offer_a_business_entry_without_turning_status_queries_into_actions() {
        for text in ["给供应商付款", "请帮我给供应商付款！", "为这张采购单付款"]
        {
            assert!(is_purchase_payment_request(text));
        }
        for text in [
            "给供应商付款了吗？",
            "这笔采购款付清了吗？",
            "先不要给供应商付款",
        ] {
            assert!(!is_purchase_payment_request(text));
        }
        let order = Uuid::new_v4();
        let answer = Answer::purchase_payment(Some(order));
        assert!(answer.facts.is_empty() && answer.evidence.is_empty());
        assert_eq!(
            json!(answer)["action"],
            json!({"kind":"purchase_payment","order_id":order})
        );
        assert!(Answer::purchase_payment(None).action.is_none());
    }

    #[test]
    fn receipt_posting_commands_offer_guidance_without_confusing_status_queries() {
        for text in ["把这批货过账", "麻烦 将这张收货单过账！", "请办理收货过账"]
        {
            assert!(is_receipt_posting_request(text), "{text}");
        }
        for text in ["这批货已过账吗？", "收货怎么过账？", "先不要收货过账"] {
            assert!(!is_receipt_posting_request(text), "{text}");
        }
        let answer = Answer::receipt_posting();
        assert!(answer.text.contains("没有保存或过账"));
        assert!(answer.text.contains("先保存收货草稿"));
        assert!(answer.evidence.is_empty() && answer.action.is_none());
    }

    #[test]
    fn spoken_product_questions_bind_the_name_without_affecting_general_inventory_queries() {
        for question in [
            "上周纯牛奶损耗多少？",
            "请查纯牛奶上周的损耗",
            "纯牛奶库存有多少件？",
        ] {
            let plan = window_plan(question, None, Filters::default());
            assert!(plan.calls.is_empty(), "{question}");
            assert_eq!(
                plan.lookup.unwrap().args,
                json!({"kind":"sku","query":"纯牛奶"}),
                "{question}"
            );
        }
        for question in [
            "查一下库存",
            "查看上周库存和损耗",
            "对比上周和上个月的库存",
            "上周期末库存",
        ] {
            let plan = window_plan(question, None, Filters::default());
            assert!(
                plan.lookup.is_none() && !plan.calls.is_empty(),
                "{question}"
            );
        }
    }

    #[test]
    fn metric_clarification_carries_the_named_scope_and_original_week_across_a_later_reply() {
        let warehouse = Uuid::new_v4();
        let pending = window_plan(
            "看看纯牛奶上周的情况",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
        );
        assert!(
            pending.awaiting_inventory_metric
                && pending.intent.is_none()
                && pending.calls.is_empty()
        );
        assert_eq!(pending.lookup.as_ref().unwrap().args["query"], "纯牛奶");
        let followup = |text: &str, prior: &Plan| {
            plan(
                &Input {
                    text: text.into(),
                    timezone: None,
                    context: Filters::default(),
                    reply_to_run_id: None,
                    resume_from_run_id: None,
                    start_new_task: false,
                },
                Some(prior),
                None,
                Calendar {
                    received_at: "2026-11-23T01:00:00Z".parse().unwrap(),
                    timezone: chrono_tz::Asia::Shanghai,
                    week: Weekday::Mon,
                    turn: 2,
                    revision: 2,
                    previous_accounting_period: None,
                },
                None,
            )
        };
        let reconfirm = followup("对。", &pending);
        assert!(reconfirm.awaiting_inventory_metric && reconfirm.calls.is_empty());
        assert_eq!(reconfirm.window, pending.window);
        let selected = followup("查损耗，件数和成本都要", &reconfirm);
        assert_eq!(selected.intent, Some(Intent::Loss));
        assert_eq!(selected.window, pending.window);
        assert_eq!(selected.filters.warehouse_ids, vec![warehouse]);
        assert_eq!(selected.lookup.unwrap().args["query"], "纯牛奶");
        assert!(selected.calls.is_empty());
        let replacement = followup("今天的库存", &pending);
        assert_ne!(replacement.window, pending.window);
        assert!(replacement.lookup.is_none() && !replacement.calls.is_empty());
    }

    #[test]
    fn metric_clarification_preserves_both_named_filters_and_resolves_the_period_once() {
        for question in [
            "看看上周仓库「华南」商品「纯牛奶」的情况",
            "上周只看华南仓的纯牛奶情况",
            "上周仓库「华南」商品「纯牛奶」",
        ] {
            let first = window_plan(question, None, Filters::default());
            let pair = first.catalogue_pair.as_ref().expect(question);
            assert_eq!(pair.warehouse.call.args["query"], "华南");
            assert_eq!(pair.product.call.args["query"], "纯牛奶");
            assert!(first.awaiting_inventory_metric && first.calls.is_empty());
            let ack = window_plan("对。", Some(&first), Filters::default());
            assert!(ack.awaiting_inventory_metric && ack.calls.is_empty());
            let next = plan(
                &Input {
                    text: "净报损".into(),
                    timezone: None,
                    reply_to_run_id: None,
                    resume_from_run_id: None,
                    start_new_task: false,
                    context: Filters {
                        warehouse_ids: vec![Uuid::new_v4()],
                        ..Filters::default()
                    },
                },
                Some(&ack),
                None,
                Calendar {
                    received_at: "2026-11-23T08:00:00Z".parse().unwrap(),
                    timezone: chrono_tz::Asia::Shanghai,
                    week: Weekday::Mon,
                    turn: 3,
                    revision: 2,
                    previous_accounting_period: None,
                },
                Some(Uuid::new_v4()),
            );
            assert_eq!(next.intent, Some(Intent::Loss));
            assert_eq!(next.window, first.window);
            assert!(next.filters.warehouse_ids.is_empty() && next.calls.is_empty());
            let carried = next.catalogue_pair.unwrap();
            assert_eq!(carried.warehouse.call.args, pair.warehouse.call.args);
            assert_eq!(carried.product.call.args, pair.product.call.args);
        }
        let without_date = window_plan("仓库「华南」商品「上周牌牛奶」", None, Filters::default());
        assert!(without_date.awaiting_inventory_metric && without_date.catalogue_pair.is_some());
        assert_eq!(without_date.window.unwrap().expression, "今天");
        let quoted = window_plan(
            "仓库「库存仓」商品「上周盘亏核算卡」",
            None,
            Filters::default(),
        );
        assert!(quoted.awaiting_inventory_metric && quoted.missing.is_empty());
        assert_eq!(quoted.window.unwrap().expression, "今天");
        let explicit = window_plan(
            "上周仓库「本周库存仓」商品「最大容量盒」的净报损",
            None,
            Filters::default(),
        );
        assert_eq!(explicit.intent, Some(Intent::Loss));
        assert_eq!(explicit.window.unwrap().expression, "上周");
        assert!(explicit.rank_by.is_none());
    }

    #[test]
    fn confirmed_catalogue_choice_keeps_the_admitted_relative_period() {
        let sku = Uuid::new_v4();
        let warehouse = Uuid::new_v4();
        let original = window_plan(
            "上周库存",
            None,
            Filters {
                sku_ids: vec![sku],
                ..Filters::default()
            },
        );
        let mut followup = window_plan("再往前一周，只看A仓", Some(&original), Filters::default());
        let admitted = followup.window.clone().unwrap();
        assert_ne!(admitted, original.window.unwrap());
        assert_eq!(followup.lookup.as_ref().unwrap().args["query"], "A");
        followup.apply_catalogue_choice(
            &Input {
                text: "再往前一周，只看A仓".into(),
                timezone: None,
                context: Filters::default(),
                reply_to_run_id: None,
                resume_from_run_id: None,
                start_new_task: false,
            },
            Filters {
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
        );
        assert_eq!(followup.window.as_ref(), Some(&admitted));
        assert!(followup.lookup.is_none());
        let [call] = followup.calls.as_slice() else {
            panic!("expected one period tool call");
        };
        assert_eq!(call.args["start"], json!(admitted.start_inclusive));
        assert_eq!(call.args["end"], json!(admitted.end_exclusive));
        assert_eq!(call.args["warehouse_ids"], json!([warehouse]));
        assert_eq!(call.args["sku_ids"], json!([sku]));
    }

    #[test]
    fn catalogue_rejects_an_unconfirmed_name_or_partial_set() {
        let mut data = json!({"query":"milk","coverage":"complete","items":[
            {"code":"M10","name":"Milk 1L"},
            {"code":"M25","name":"Milk 250mL"}
        ]});
        assert_eq!(unique_catalogue_match(&data), None);
        data["items"][1]["code"] = json!("MILK");
        assert_eq!(unique_catalogue_match(&data), Some(1));
        data["items"][0]["name"] = json!("Milk");
        assert_eq!(unique_catalogue_match(&data), None);
        data["items"].as_array_mut().unwrap().remove(0);
        data["coverage"] = json!("partial");
        assert_eq!(unique_catalogue_match(&data), None);
        let unresolved = window_plan("仓库「A」商品「纯牛奶」的库存", None, Filters::default());
        let pair = unresolved.catalogue_pair.unwrap();
        assert_eq!(pair.warehouse.call.args["query"], "A");
        assert_eq!(pair.product.call.args["query"], "纯牛奶");
        assert!(unresolved.clarification.is_none() && unresolved.calls.is_empty());
    }

    #[test]
    fn named_warehouse_and_product_keep_both_constraints_through_a_date_change() {
        let warehouse = Candidate {
            label: "华南 · MAIN".into(),
            text: "按已选范围继续".into(),
            code: Some("MAIN".into()),
            context: Filters {
                warehouse_ids: vec![Uuid::new_v4()],
                ..Filters::default()
            },
            specification: None,
        };
        let product = Candidate {
            label: "纯牛奶 · MILK-250".into(),
            text: "按已选范围继续".into(),
            code: Some("MILK-250".into()),
            context: Filters {
                sku_ids: vec![Uuid::new_v4()],
                ..Filters::default()
            },
            specification: Some("250 mL".into()),
        };
        let mut original = window_plan("上周只看华南仓的纯牛奶净报损", None, Filters::default());
        let pair = original
            .catalogue_pair
            .as_mut()
            .expect("both named filters");
        assert_eq!(pair.warehouse.call.args["query"], "华南");
        assert_eq!(pair.product.call.args["query"], "纯牛奶");
        pair.warehouse.confirmation = Some(CatalogueConfirmation::Selected(warehouse.clone()));
        pair.product.confirmation = Some(CatalogueConfirmation::SelectAgain);
        pair.asking = Some(CatalogueKind::Product);

        let moved = window_plan("再往前一周", Some(&original), Filters::default());
        assert!(moved.calls.is_empty());
        assert_ne!(moved.window, original.window);
        let pair = moved.catalogue_pair.unwrap();
        assert!(matches!(
            pair.warehouse.confirmation,
            Some(CatalogueConfirmation::Selected(_))
        ));
        assert!(matches!(
            pair.product.confirmation,
            Some(CatalogueConfirmation::SelectAgain)
        ));

        let mut confirmed = original
            .resume_catalogue(
                &Input {
                    text: "250mL 装".into(),
                    timezone: None,
                    context: Filters::default(),
                    reply_to_run_id: None,
                    resume_from_run_id: None,
                    start_new_task: false,
                },
                std::slice::from_ref(&product),
            )
            .unwrap();
        let pair = confirmed.catalogue_pair.as_ref().unwrap();
        assert!(matches!(
            pair.warehouse.confirmation,
            Some(CatalogueConfirmation::Selected(_))
        ));
        assert!(matches!(
            pair.product.confirmation,
            Some(CatalogueConfirmation::Selected(_))
        ));
        let (warehouse_ids, sku_ids) = (
            warehouse.context.warehouse_ids.clone(),
            product.context.sku_ids.clone(),
        );
        confirmed.apply_catalogue_pair(warehouse, product);
        assert_eq!(confirmed.window, original.window);
        assert_eq!(
            confirmed.calls[0].args["warehouse_ids"],
            json!(warehouse_ids)
        );
        assert_eq!(confirmed.calls[0].args["sku_ids"], json!(sku_ids));
    }

    #[test]
    fn catalogue_reply_requires_a_unique_offered_specification_and_keeps_the_original_scope() {
        let sku = Uuid::new_v4();
        let warehouse = Uuid::new_v4();
        let original = window_plan(
            "上周纯牛奶的净报损",
            None,
            Filters {
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
        );
        let lookup = original.lookup.as_ref().unwrap();
        let entries = json!({"source":"psi-server","kind":"sku","query":"纯牛奶",
        "read_at":"2026-11-22T12:00:00Z","coverage":"complete","items":[
            {"id":sku,"name":"纯牛奶","code":"MILK-250","specification":"250 mL"},
            {"id":Uuid::new_v4(),"name":"纯牛奶","code":"MILK-1L","specification":"1 L"}
        ]});
        let candidates = catalogue_candidates(lookup, &entries).unwrap();
        let reply = |text: &str| Input {
            text: text.into(),
            timezone: None,
            context: Filters::default(),
            reply_to_run_id: None,
            resume_from_run_id: None,
            start_new_task: false,
        };
        let mut next = original
            .resume_catalogue(&reply("我选 250 mL 装"), &candidates)
            .unwrap();
        let Some(CatalogueConfirmation::Selected(expected)) = &next.catalogue_confirmation else {
            panic!("expected a selected candidate")
        };
        assert!(expected.matches_current(&candidates[0]));
        assert!(!expected.matches_current(&candidates[1]));
        let mut changed = candidates[0].clone();
        changed.specification = Some("300 mL".into());
        assert!(!expected.matches_current(&changed));
        next.apply_catalogue_choice(&reply("我选 250 mL 装"), candidates[0].context.clone());
        assert_eq!(next.window, original.window);
        assert!(next.catalogue_confirmation.is_none() && next.lookup.is_none());
        assert_eq!(next.calls[0].args["sku_ids"], json!([sku]));
        assert_eq!(next.calls[0].args["warehouse_ids"], json!([warehouse]));
        assert!(matches!(
            original
                .resume_catalogue(&reply("500 mL"), &candidates)
                .unwrap()
                .catalogue_confirmation,
            Some(CatalogueConfirmation::SelectAgain)
        ));
        let mut duplicate = candidates[1].clone();
        duplicate.specification = Some("250mL".into());
        assert!(matches!(
            original
                .resume_catalogue(&reply("250mL"), &[candidates[0].clone(), duplicate])
                .unwrap()
                .catalogue_confirmation,
            Some(CatalogueConfirmation::SelectAgain)
        ));
        assert!(
            original
                .resume_catalogue(&reply("今天的库存"), &candidates)
                .is_none()
        );
    }

    #[test]
    fn warehouse_reselection_keeps_period_and_replaces_only_the_warehouse() {
        let old = Uuid::new_v4();
        let replacement = Uuid::new_v4();
        let sku = Uuid::new_v4();
        let context = Filters {
            warehouse_ids: vec![old],
            sku_ids: vec![sku],
            ..Filters::default()
        };
        let mut refused = window_plan("对比上周和上个月的库存和损耗", None, context);
        assert_eq!(refused.calls.len(), 2);
        refused.require_warehouse_choice();
        assert!(refused.choose_warehouse && refused.calls.is_empty());
        assert!(refused.filters.warehouse_ids.is_empty());

        let later = |text: &str, warehouse_ids| {
            plan(
                &Input {
                    text: text.into(),
                    timezone: None,
                    context: Filters {
                        warehouse_ids,
                        ..Filters::default()
                    },
                    reply_to_run_id: None,
                    resume_from_run_id: None,
                    start_new_task: false,
                },
                Some(&refused),
                None,
                Calendar {
                    received_at: "2026-11-26T02:00:00Z".parse().unwrap(),
                    timezone: chrono_tz::Asia::Shanghai,
                    week: Weekday::Mon,
                    turn: 2,
                    revision: 1,
                    previous_accounting_period: None,
                },
                Some(old),
            )
        };
        let empty = later("按已选范围继续", vec![]);
        assert!(empty.choose_warehouse && empty.calls.is_empty());
        let ready = later("按已选范围继续", vec![replacement]);
        assert!(!ready.choose_warehouse && ready.clarification.is_none());
        assert_eq!(ready.window, refused.window);
        assert_eq!(ready.comparison, refused.comparison);
        assert_eq!(ready.calls.len(), 2);
        assert!(ready.calls.iter().all(|call| {
            call.args["warehouse_ids"] == json!([replacement])
                && call.args["sku_ids"] == json!([sku])
        }));
        let changed = later("今天呢", vec![replacement]);
        assert!(changed.window.unwrap().start_inclusive > ready.window.unwrap().start_inclusive);
    }

    #[test]
    fn comparison_keeps_two_bound_calls_and_shifts_only_the_selected_period() {
        let comparison = window_plan("对比上周和上个月的库存和损耗", None, Filters::default());
        assert_eq!(comparison.calls.len(), 2);
        let (primary, role) = comparison.period(&comparison.calls[0]);
        assert_eq!(role, Some(PeriodRole::Primary));
        let (secondary, role) = comparison.period(&comparison.calls[1]);
        assert_eq!(role, Some(PeriodRole::Comparison));
        assert_ne!(primary, secondary);

        let warehouse = Uuid::new_v4();
        let narrowed = window_plan(
            "只看这个仓",
            Some(&comparison),
            Filters {
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
        );
        assert_eq!(narrowed.calls.len(), 2);
        assert!(
            narrowed
                .calls
                .iter()
                .all(|call| call.args["warehouse_ids"] == json!([warehouse]))
        );

        let pending = window_plan("再往前一周呢", Some(&narrowed), Filters::default());
        assert!(pending.calls.is_empty() && pending.clarification.is_some());
        let selected = window_plan("对照期", Some(&pending), Filters::default());
        assert_eq!(selected.calls.len(), 1);
        assert!(selected.comparison.is_none());
        let shifted = selected.window.unwrap();
        let secondary = secondary.unwrap();
        assert_eq!(
            secondary.start_inclusive - shifted.start_inclusive,
            chrono::Duration::weeks(1)
        );
        assert_eq!(
            secondary.end_exclusive - shifted.end_exclusive,
            chrono::Duration::weeks(1)
        );
    }

    #[test]
    fn accounting_choice_keeps_the_original_dates_and_version_across_new_year() {
        let before = Calendar {
            received_at: "2026-12-31T14:00:00Z".parse().unwrap(),
            timezone: chrono_tz::Asia::Shanghai,
            week: Weekday::Mon,
            turn: 1,
            revision: 2,
            previous_accounting_period: Some(AccountingPeriod {
                start: "2026-11-26".parse().unwrap(),
                end: "2026-12-26".parse().unwrap(),
            }),
        };
        let after = Calendar {
            received_at: "2026-12-31T16:01:00Z".parse().unwrap(),
            turn: 2,
            revision: 3,
            previous_accounting_period: None,
            ..before
        };
        let input = |text: &str| Input {
            text: text.into(),
            timezone: None,
            context: Filters::default(),
            reply_to_run_id: None,
            resume_from_run_id: None,
            start_new_task: false,
        };
        let pending = plan(&input("上一期损耗"), None, None, before, None);
        let choices = pending.time_choices();
        assert_eq!(choices.len(), 2);
        assert!(pending.calls.is_empty());
        for choice in choices {
            let selected = plan(&input(&choice.label), Some(&pending), None, after, None);
            assert_eq!(selected.window.as_ref(), Some(&choice.window));
            assert_eq!(choice.window.calendar_revision, Some(2));
            assert_eq!(choice.window.received_at, before.received_at);
            assert_eq!(selected.calls.len(), 1);
        }
        assert_eq!(
            pending.time_choices()[0]
                .window
                .start_inclusive
                .to_rfc3339(),
            "2026-10-31T16:00:00+00:00"
        );
        let absent = plan(&input("上个账期损耗"), None, None, after, None);
        assert!(absent.calls.is_empty() && absent.clarification.is_some());
    }

    #[test]
    fn refund_contract_requires_both_scopes_and_does_not_claim_simulated_amounts() {
        let tool = Tool::PaymentRefundSummary;
        assert!(
            tool.delegated_scopes(&["payment.refunds.read".into()])
                .is_none()
        );
        assert_eq!(
            tool.delegated_scopes(&[
                "payment.refunds.read".into(),
                "payment.operations.read".into()
            ])
            .unwrap()
            .len(),
            2
        );
        let payment = Uuid::new_v4();
        let selected = window_plan(
            &format!("原收款 {payment} 的当前可退额度"),
            None,
            Filters::default(),
        );
        assert_eq!(selected.calls[0].tool, tool);
        let past = window_plan(
            &format!("原收款 {payment} 上周的可退额度"),
            None,
            Filters::default(),
        );
        assert!(past.calls.is_empty() && past.clarification.is_some());
        let mut response = json!({"source":"payment-server","read_at":"2026-11-26T02:00:00Z",
            "coverage":"complete","payment_id":payment,"simulated":true,"currency":"CNY","refundable_minor":"4500"});
        let (_, facts, _) =
            check_result(&selected.calls[0], &response, None, Uuid::new_v4(), None).unwrap();
        assert!(facts.iter().all(|fact| fact.unit.is_none()));
        response["simulated"] = json!(false);
        assert!(check_result(&selected.calls[0], &response, None, Uuid::new_v4(), None).is_err());
    }

    #[test]
    fn sale_return_followups_keep_the_order_and_use_the_original_shipment() {
        let order = Uuid::new_v4();
        let first = window_plan(
            &format!("查询销售单 SO-{order} 的履约。"),
            None,
            Filters::default(),
        );
        let followup = window_plan("退货对应哪次发货？", Some(&first), Filters::default());
        assert_eq!(followup.intent, Some(Intent::Sales));
        let call = &followup.calls[0];
        assert_eq!(
            call.args,
            json!({"order_kind":"sales","order_id":order,"include_sales_documents":true})
        );
        let refund = window_plan("这笔退款了吗？", Some(&followup), Filters::default());
        assert_eq!(refund.intent, Some(Intent::Sales));
        assert_eq!(refund.calls[0].args, call.args);
        assert!(
            refund
                .missing
                .iter()
                .any(|item| item.contains("财务退款凭证"))
        );

        let data = json!({
            "source":"psi-server","read_at":"2026-11-29T02:00:00Z","coverage":"complete",
            "order_kind":"sales","order_id":order,"rows":[{
                "line_no":1,"base_unit":"件","fulfilled_qty":"8","remaining_qty":"0","returned_qty":"1",
                "sales_documents":[
                    {"kind":"shipment","quantity":"5","doc_no":"SH-original"},
                    {"kind":"sales_return","quantity":"1","doc_no":"SR-return","original_shipment_no":"SH-original"},
                ],
            }]
        });
        let (_, facts, _) = check_result(call, &data, None, Uuid::new_v4(), None).unwrap();
        assert!(facts.iter().any(|fact| {
            fact.label == "退货单 SR-return · 原发货单" && fact.value == "SH-original"
        }));
    }

    #[test]
    fn finance_partner_id_binds_only_when_its_type_is_unambiguous() {
        let partner = Uuid::new_v4();
        let selected = window_plan(
            &format!("查询往来单位 {partner} 的应收账款。"),
            None,
            Filters::default(),
        );
        assert_eq!(selected.calls[0].tool, Tool::FinanceOpenItems);
        assert_eq!(selected.calls[0].args["partner_id"], json!(partner));
        assert_eq!(selected.calls[0].args["book"], "customer");
        let ambiguous = window_plan(
            &format!("查询 {partner} 的应收账款。"),
            None,
            Filters::default(),
        );
        assert!(ambiguous.calls.is_empty() && ambiguous.clarification.is_some());
    }

    #[test]
    fn refund_question_keeps_the_finance_instruction_and_its_current_scope() {
        let instruction = Uuid::new_v4();
        let org = Uuid::new_v4();
        let selected = window_plan(
            "这张资金指令的当前可退款余额是多少？",
            None,
            Filters {
                reference: Some(Reference {
                    kind: ReferenceKind::Instruction,
                    id: instruction,
                }),
                ..Filters::default()
            },
        );
        let [call] = selected.calls.as_slice() else {
            panic!("expected the original instruction")
        };
        assert_eq!(call.tool, Tool::FinanceInstructionStatus);
        assert_eq!(
            call.args,
            json!({"instruction_id":instruction,"include_refund_balance":true})
        );
        assert!(selected.clarification.is_none());

        let mut response = json!({
            "source":"finance-server","read_at":"2026-11-29T02:00:00Z","coverage":"complete",
            "id":instruction,"kind":"collection","status":"succeeded","currency":"CNY",
            "amount_minor":"40582","applied_minor":"40582",
            "channel":{"coverage":"partial","missing":"restricted"},
        });
        let check = |data: &Value| check_result(call, data, None, org, None);
        let (_, facts, gaps) = check(&response).unwrap();
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "指令金额" && fact.value == "405.82")
        );
        assert!(!facts.iter().any(|fact| fact.label.contains("可退款")));
        assert!(gaps[0].contains("当前权限无法读取"));

        response["channel"] = json!({
            "coverage":"complete","simulated":true,"refund_balance":{
                "payment_id":instruction,"currency":"CNY","paid_minor":"40582","refunded_minor":"22372",
                "refund_held_minor":"0","refundable_minor":"18210",
            }
        });
        let (_, facts, gaps) = check(&response).unwrap();
        assert!(gaps.is_empty());
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "当前可退款余额" && fact.value == "182.10")
        );
        assert!(facts.iter().any(|fact| fact.value == "模拟回执，仅供联调"));
        response["channel"]["refund_balance"]["refundable_minor"] = json!("18211");
        assert!(check(&response).is_err());
    }

    #[test]
    fn finance_difference_uses_business_labels_and_both_verified_amounts() {
        let difference = Uuid::new_v4();
        let call = Call {
            tool: Tool::FinanceDifferences,
            args: json!({"limit":25}),
        };
        let data = json!({
            "source":"finance-server",
            "coverage":"complete",
            "read_at":"2026-11-29T02:00:00Z",
            "items":[{
                "difference_id":difference,
                "status":"open",
                "reason_code":"BANK_MATCH_NOT_BALANCED",
                "currency":"CNY",
                "expected_minor":"1",
                "actual_minor":"40528"
            }],
            "next_cursor":null
        });
        let (_, facts, gaps) = check_result(&call, &data, None, Uuid::new_v4(), None).unwrap();
        let value = |label: &str| {
            facts
                .iter()
                .find(|fact| fact.label == label)
                .map(|fact| fact.value.as_str())
        };
        assert!(gaps.is_empty());
        assert_eq!(value("差异 1 · 状态"), Some("待处理"));
        assert_eq!(value("差异 1 · 原因"), Some("银行匹配金额不平"));
        assert_eq!(value("差异 1 · 预期金额"), Some("0.01"));
        assert_eq!(value("差异 1 · 实际金额"), Some("405.28"));
        assert_eq!(
            value("差异 1 · 差异编号"),
            Some(difference.to_string().as_str())
        );
    }

    #[test]
    fn refund_balance_reconciles_confirmed_rows_and_pending_holds() {
        let payment = Uuid::new_v4();
        let org = Uuid::new_v4();
        let call = Call {
            tool: Tool::PaymentRefundSummary,
            args: json!({"payment_id":payment,"limit":25}),
        };
        let mut response = json!({"source":"payment-server","read_at":"2026-11-26T02:00:00Z",
        "coverage":"complete","payment_id":payment,"simulated":false,"currency":"CNY",
        "requested_amount_minor":"11000","confirmed_amount_minor":"10000","refunded_minor":"3000",
        "refund_held_minor":"2500","refundable_minor":"4500","refunds":[
            {"refund_id":Uuid::new_v4(),"requested_amount_minor":"3500","confirmed_amount_minor":"3000","status":"succeeded"},
            {"refund_id":Uuid::new_v4(),"requested_amount_minor":"2500","confirmed_amount_minor":null,"status":"unknown"}
        ]});
        let check = |receipt: &Value| check_result(&call, receipt, None, org, None);
        let (_, facts, gaps) = check(&response).unwrap();
        assert!(gaps.is_empty());
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "当前可退额度" && fact.value == "45.00")
        );
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "退款 1 · 确认金额" && fact.value == "30.00")
        );
        assert!(!facts.iter().any(|fact| fact.label == "退款 2 · 确认金额"));

        let mut invalid = response.clone();
        invalid["refundable_minor"] = json!("4501");
        assert!(check(&invalid).is_err());
        invalid = response.clone();
        invalid["refunds"][0]["confirmed_amount_minor"] = json!("3501");
        assert!(check(&invalid).is_err());
        invalid = response.clone();
        invalid["refunds"][1]["refund_id"] = invalid["refunds"][0]["refund_id"].clone();
        assert!(check(&invalid).is_err());
        invalid = response.clone();
        invalid["refunds"].as_array_mut().unwrap().pop();
        assert!(check(&invalid).is_err());
        invalid["next_cursor"] = json!("next");
        assert!(!check(&invalid).unwrap().2.is_empty());

        response["refunds"][1]["effective_status"] = json!("failed");
        response["refund_held_minor"] = json!("0");
        response["refundable_minor"] = json!("7000");
        let (_, facts, _) = check(&response).unwrap();
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "当前可退额度" && fact.value == "70.00")
        );
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "退款 2 · 渠道状态" && fact.value == "执行失败")
        );

        response["coverage"] = json!("partial");
        let (_, facts, gaps) = check(&response).unwrap();
        assert!(!gaps.is_empty() && !facts.iter().any(|fact| fact.label == "当前可退额度"));
    }

    #[test]
    fn settlement_amounts_require_an_explicit_real_receipt() {
        let settlement = Uuid::new_v4();
        let org = Uuid::new_v4();
        let call = Call {
            tool: Tool::FinanceSettlementEvidence,
            args: json!({"settlement_id":settlement}),
        };
        let mut response = json!({
            "source":"finance-server", "read_at":"2026-11-26T02:00:00Z",
            "coverage":"complete",
            "data":{
                "settlement_id":settlement, "source":"payment", "status":"posted",
                "book":"supplier", "currency":"CNY", "amount_minor":"9000", "applied_minor":"5000"
            }
        });
        assert!(matches!(
            check_result(&call, &response, None, org, None),
            Err(Error::Unavailable)
        ));
        response["data"]["simulated"] = json!(true);
        let (_, facts, _) = check_result(&call, &response, None, org, None).unwrap();
        assert!(facts.iter().all(|fact| fact.unit.is_none()));
        assert!(facts.iter().any(|fact| fact.value == "模拟回执，仅供联调"));

        response["data"]["simulated"] = json!(false);
        let (_, facts, _) = check_result(&call, &response, None, org, None).unwrap();
        assert!(
            facts
                .iter()
                .any(|fact| fact.label == "渠道实付凭证金额" && fact.value == "90.00")
        );
    }

    #[test]
    fn clarification_scope_never_allows_implicit_expansion() {
        let previous = window_plan("上周库存和损耗", None, Filters::default());
        let ambiguous = window_plan("只看 A 仓", Some(&previous), Filters::default());
        assert_eq!(ambiguous.calls.len(), 0);
        assert_eq!(ambiguous.lookup.as_ref().unwrap().args["kind"], "warehouse");
        let warehouse = Uuid::new_v4();
        let next = window_plan(
            "按已选范围继续",
            Some(&ambiguous),
            Filters {
                warehouse_ids: vec![warehouse],
                ..Filters::default()
            },
        );
        assert_eq!(next.window, previous.window);
        assert_eq!(next.calls[0].args["warehouse_ids"], json!([warehouse]));
    }

    #[test]
    fn purchase_history_uses_the_exact_cutoff_and_keeps_the_order_on_followup() {
        let order = Uuid::new_v4();
        let initial = window_plan(
            "截至上周日，这笔采购款付清了吗",
            None,
            Filters {
                reference: Some(Reference {
                    kind: ReferenceKind::PurchaseOrder,
                    id: order,
                }),
                ..Filters::default()
            },
        );
        assert!(initial.clarification.is_none());
        assert_eq!(initial.calls.len(), 1);
        assert_eq!(initial.calls[0].args["as_of"], "2026-11-15T16:00:00Z");
        let followup = window_plan("截至昨天呢", Some(&initial), Filters::default());
        assert_eq!(followup.calls.len(), 1);
        assert_eq!(followup.calls[0].args["order_id"], json!(order));
        assert_eq!(followup.calls[0].args["as_of"], "2026-11-21T16:00:00Z");
        let explicit = window_plan(
            "截至 2026-11-22T09:54:32.123456+08:00 呢",
            Some(&initial),
            Filters::default(),
        );
        assert_eq!(
            explicit.calls[0].args["as_of"],
            "2026-11-22T01:54:32.123456Z"
        );
        let current = window_plan("改查当前账面", Some(&initial), Filters::default());
        assert_eq!(current.calls.len(), 1);
        assert_eq!(current.calls[0].tool, Tool::OrderFulfillment);
        assert_eq!(current.calls[0].args["order_id"], json!(order));
        assert!(current.calls[0].args.get("as_of").is_none());
    }

    #[test]
    fn renders_source_cost_only_on_a_verified_inventory_window() {
        let plan = window_plan("上周库存和损耗", None, Filters::default());
        let call = &plan.calls[0];
        let snapshot = Uuid::new_v4();
        let warehouse = Uuid::new_v4();
        let sku = Uuid::new_v4();
        let mut response = json!({
            "source":"psi-server","coverage":"complete","evidence_ref":snapshot,
            "read_at":"2026-11-26T02:00:00Z","covered_until":call.args["end"],"warehouse_ids":[warehouse],
            "scope":{"loss_basis":"net_posted_loss","coverage":"selected_warehouses"},"time_basis":"posting.posted_at","timezone":"Asia/Shanghai",
            "start_inclusive":call.args["start"],"as_of_exclusive":call.args["end"],
            "currency":"CNY","cost_visible":true,
            "rows":[{"sku_id":sku,"sku_name":"示例商品","base_unit":"件","closing_qty":"14.000000","loss_qty":"2",
                "closing_value_minor":"16800","loss_value_minor":"2400"}]
        });
        let (evidence, facts, missing) = check_result(
            call,
            &response,
            plan.window.as_ref(),
            Uuid::new_v4(),
            plan.intent,
        )
        .unwrap();
        let answer = Answer::render(facts, &[evidence], missing);
        assert!(answer.text.contains("168.00元"));
        assert!(answer.text.contains("14件"));
        assert!(answer.text.contains("按可见仓合计"));
        assert!(
            answer
                .facts
                .iter()
                .any(|fact| fact.value == "24.00" && fact.cost)
        );
        response["cost_visible"] = json!(false);
        let (_, facts, _) = check_result(
            call,
            &response,
            plan.window.as_ref(),
            Uuid::new_v4(),
            plan.intent,
        )
        .unwrap();
        assert!(facts.iter().all(|fact| !fact.cost));
        let check = |data: &Value| {
            check_result(
                call,
                data,
                plan.window.as_ref(),
                Uuid::new_v4(),
                plan.intent,
            )
        };
        for invalid in [
            json!("99e1"),
            json!("未知"),
            json!(true),
            json!("1.1234567"),
        ] {
            let mut invalid_response = response.clone();
            invalid_response["rows"][0]["closing_qty"] = invalid;
            assert!(check(&invalid_response).is_err());
        }
        let mut duplicate = response.clone();
        duplicate["rows"] = json!([response["rows"][0], response["rows"][0]]);
        assert!(check(&duplicate).is_err());
        let mut wrong_sku = response.clone();
        wrong_sku["scope"]["sku_ids"] = json!([sku]);
        wrong_sku["rows"][0]["sku_id"] = json!(Uuid::new_v4());
        let mut filtered = call.clone();
        filtered.args["sku_ids"] = json!([sku]);
        assert!(
            check_result(
                &filtered,
                &wrong_sku,
                plan.window.as_ref(),
                Uuid::new_v4(),
                plan.intent
            )
            .is_err()
        );
        let mut reversed = response.clone();
        reversed["rows"][0]["loss_qty"] = json!("-02.000000");
        assert!(
            check(&reversed)
                .unwrap()
                .1
                .iter()
                .any(|fact| fact.value == "-2")
        );
        let mut statistical_plan = plan.clone();
        let request =
            serde_json::from_value(json!({"operation":"sum","metric":"inventory_loss_value"}))
                .unwrap();
        analysis::apply(
            &mut statistical_plan,
            Some(&request),
            None,
            &["psi.inventory.read".into()],
        );
        let aggregate = |data: &Value| {
            check_planned_result(
                call,
                data,
                plan.window.as_ref(),
                Uuid::new_v4(),
                plan.intent,
                statistical_plan.analysis.as_ref(),
            )
            .unwrap()
        };
        let mut summarized = response.clone();
        summarized["rows"] = json!(
            (0..105)
                .map(|_| { json!({"sku_id":Uuid::new_v4(),"loss_value_minor":"100"}) })
                .collect::<Vec<_>>()
        );
        assert!(aggregate(&summarized).1.is_empty());
        summarized["cost_visible"] = json!(true);
        let (_, facts, missing) = aggregate(&summarized);
        assert!(missing.is_empty());
        assert_eq!(facts.len(), 1);
        assert!(facts[0].cost);
        assert_eq!(facts[0].value, "105.00");
        response["as_of_exclusive"] = json!("2026-11-26T02:00:00Z");
        assert!(
            check_result(
                call,
                &response,
                plan.window.as_ref(),
                Uuid::new_v4(),
                plan.intent
            )
            .is_err()
        );
    }

    #[test]
    fn answers_display_exact_report_boundaries_across_a_clock_change() {
        let start = "2026-11-01T08:15:00Z".parse().unwrap();
        let end = "2026-11-01T09:15:00.123456Z".parse().unwrap();
        let timezone = chrono_tz::America::Los_Angeles;
        let mut evidence = Evidence {
            id: Uuid::new_v4(),
            call: Call {
                tool: Tool::InventoryPeriodSummary,
                args: json!({}),
            },
            read_at: end,
            source_watermark: None,
            snapshot: None,
            window: Some(Window {
                start_inclusive: start,
                end_exclusive: end,
                timezone,
                received_at: end,
                expression: "今日".into(),
                turn: 1,
                calendar_revision: None,
            }),
            cutoff: None,
            period_role: None,
            warehouses: vec![],
            warehouse_scope: None,
            warehouse_labels: Vec::new(),
            consistency: None,
            has_more_finance_rows: None,
            target: None,
        };
        let fact = Fact {
            label: "期末库存".into(),
            value: "14".into(),
            unit: Some("件".into()),
            evidence_id: evidence.id,
            dependencies: vec![],
            cost: false,
        };
        let answer = Answer::render(vec![fact], std::slice::from_ref(&evidence), vec![]);
        assert!(answer.text.contains(
            "2026-11-01 01:15:00 -07:00 至 2026-11-01 01:15:00.123456 -08:00（截止不含，America/Los_Angeles）"
        ));

        evidence.call.tool = Tool::FinanceOpenItems;
        evidence.window = None;
        evidence.cutoff = Some(EvidenceCutoff {
            end_exclusive: end,
            timezone,
        });
        let answer = Answer::render(vec![], &[evidence], vec![]);
        assert!(answer.text.starts_with(
            "截至 2026-11-01 01:15:00.123456 -08:00（截止不含，America/Los_Angeles）"
        ));
    }

    #[test]
    fn repeated_finance_evidence_disambiguates_the_displayed_facts() {
        let org = Uuid::new_v4();
        let mut evidence = Vec::new();
        let mut facts = Vec::new();
        for amount in ["2200", "7200"] {
            let posting = Uuid::new_v4();
            let call = Call {
                tool: Tool::FinanceOpenItems,
                args: json!({"book":"supplier","posting_id":posting}),
            };
            let receipt = json!({"source":"finance-server","coverage":"complete",
            "read_at":"2026-11-26T02:00:00Z","data":{"items":[{
                "book":"supplier","posting_id":posting,"currency":"CNY",
                "applied_minor":amount,"unapplied_minor":"0"
            }]}});
            let (item, values, _) = check_result(&call, &receipt, None, org, None).unwrap();
            evidence.push(item);
            facts.extend(values);
        }
        let answer = Answer::render(facts.clone(), &evidence, vec![]);
        assert_eq!(answer.evidence[0]["display_label"], "往来账款 1");
        assert_eq!(answer.evidence[1]["display_label"], "往来账款 2");
        assert!(
            answer
                .text
                .contains("往来账款 1 · 记录 1 · 账面已核销：22.00元")
        );
        assert!(
            answer
                .text
                .contains("往来账款 2 · 记录 1 · 账面已核销：72.00元")
        );
        assert_eq!(answer.facts[1].label, "记录 1 · 账面已核销");

        facts.retain(|fact| fact.evidence_id == evidence[1].id);
        let projected = Answer::render(facts, &evidence[1..], vec![]);
        assert!(projected.evidence[0]["display_label"].is_null());
        assert!(projected.text.contains("记录 1 · 账面已核销：72.00元"));
    }

    #[test]
    fn finance_page_scope_ignores_only_the_cursor() {
        let org = Uuid::new_v4();
        let call = Call {
            tool: Tool::FinanceOpenItems,
            args: json!({"book":"supplier","posting_id":Uuid::new_v4(),"limit":25,"outstanding":true}),
        };
        let receipt = json!({"source":"finance-server","coverage":"complete",
            "read_at":"2026-11-26T02:00:00Z","data":{"items":[]}});
        let (original, _, _) = check_result(&call, &receipt, None, org, None).unwrap();
        let mut next = original.clone();
        next.call.args["cursor"] = json!("next");
        assert!(original.same_finance_query(&next));
        for (key, value) in [
            ("posting_id", json!(Uuid::new_v4())),
            ("book", json!("customer")),
            ("outstanding", json!(false)),
            ("limit", json!(50)),
            ("as_of", json!("2026-11-26T00:00:00Z")),
        ] {
            let mut different = next.clone();
            different.call.args[key] = value;
            assert!(!original.same_finance_query(&different));
        }
        next.call.tool = Tool::FinanceAllocationTrace;
        assert!(!original.same_finance_query(&next));
    }

    #[test]
    fn finance_page_recheck_preserves_the_original_page_boundary() {
        let org = Uuid::new_v4();
        let call = Call {
            tool: Tool::FinanceOpenItems,
            args: json!({"book":"supplier","limit":25}),
        };
        let mut receipt = json!({"source":"finance-server","coverage":"complete",
            "read_at":"2026-11-26T02:00:00Z","data":{
                "items":[{"book":"supplier","currency":"CNY","unapplied_minor":"7200"}],
                "next_cursor":"original"}});
        let (page, _, _) = check_result(&call, &receipt, None, org, None).unwrap();
        receipt["data"]["next_cursor"] = json!("renewed");
        assert!(page.current_cost(&receipt, org).is_ok());
        receipt["data"]["next_cursor"] = Value::Null;
        assert!(matches!(
            page.current_cost(&receipt, org),
            Err(Error::Hidden)
        ));
        let mut previous = page;
        previous.has_more_finance_rows = None;
        assert!(previous.current_cost(&receipt, org).is_ok());
    }

    #[test]
    fn an_empty_finance_page_requires_complete_coverage_and_no_continuation() {
        let org = Uuid::new_v4();
        let mut call = Call {
            tool: Tool::FinanceOpenItems,
            args: json!({"book":"supplier","limit":25}),
        };
        let mut receipt = json!({"source":"finance-server","coverage":"complete",
            "read_at":"2026-11-26T02:00:00Z","data":{"items":[],"next_cursor":null}});
        let (evidence, facts, gaps) = check_result(&call, &receipt, None, org, None).unwrap();
        assert!(gaps.is_empty());
        assert_eq!((&*facts[0].label, &*facts[0].value), ("可见记录", "未找到"));
        assert_eq!(facts[0].evidence_id, evidence.id);
        for (coverage, cursor) in [("partial", Value::Null), ("complete", json!("next"))] {
            receipt["coverage"] = json!(coverage);
            receipt["data"]["next_cursor"] = cursor;
            let (_, facts, gaps) = check_result(&call, &receipt, None, org, None).unwrap();
            assert!(facts.is_empty() && !gaps.is_empty());
            assert!(matches!(
                evidence.current_cost(&receipt, org),
                Err(Error::Hidden)
            ));
        }
        call.args["cursor"] = json!("current");
        receipt["data"]["next_cursor"] = Value::Null;
        let (_, facts, gaps) = check_result(&call, &receipt, None, org, None).unwrap();
        assert!(gaps.is_empty());
        assert_eq!(facts[0].label, "本页可见记录");
    }

    #[test]
    fn empty_loss_ranking_requires_period_coverage_and_the_requested_basis() {
        let plan = window_plan("查询上周商品损耗排行", None, Filters::default());
        let window = plan.window.unwrap();
        let snapshot = Uuid::new_v4();
        let org = Uuid::new_v4();
        let mut call = Call {
            tool: Tool::InventoryLossRanking,
            args: json!({"evidence_ref":snapshot,"rank_by":"quantity"}),
        };
        let mut receipt = json!({"source":"psi-server","coverage":"complete","evidence_ref":snapshot,
            "read_at":"2026-11-26T02:00:00Z","covered_until":window.end_exclusive,
            "warehouse_ids":[Uuid::new_v4()],"scope":{"loss_basis":"net_posted_loss","coverage":"selected_warehouses"},
            "timezone":window.timezone,"time_basis":"posting.posted_at","start_inclusive":window.start_inclusive,
            "as_of_exclusive":window.end_exclusive,"currency":"CNY","cost_visible":false,"rank_by":"quantity","rows":[]});
        let (evidence, facts, gaps) =
            check_result(&call, &receipt, Some(&window), org, None).unwrap();
        assert!(gaps.is_empty());
        assert_eq!(
            (&*facts[0].value, facts[0].unit.as_deref()),
            ("0", Some("批"))
        );
        assert!(!facts[0].cost);
        assert_eq!(facts[0].evidence_id, evidence.id);
        receipt["covered_until"] = json!(window.start_inclusive);
        let (_, facts, gaps) = check_result(&call, &receipt, Some(&window), org, None).unwrap();
        assert!(facts.is_empty() && gaps.iter().any(|gap| gap.contains("数据水位")));
        receipt["covered_until"] = json!(window.end_exclusive);
        call.args["rank_by"] = json!("cost");
        receipt["rank_by"] = json!("cost");
        assert!(matches!(
            check_result(&call, &receipt, Some(&window), org, None),
            Err(Error::Forbidden)
        ));
        receipt["cost_visible"] = json!(true);
        let (_, facts, gaps) = check_result(&call, &receipt, Some(&window), org, None).unwrap();
        assert!(gaps.is_empty() && facts[0].cost);
    }

    #[test]
    fn finance_open_items_uses_the_finance_book_contract() {
        let mut plan = window_plan("未核销的应付款", None, Filters::default());
        plan.filter_outstanding("未核销的应付款", None);
        assert_eq!(plan.intent, Some(Intent::Payables));
        assert_eq!(plan.calls[0].args["book"], "supplier");
        assert_eq!(plan.calls[0].args["outstanding"], true);
        let mut response = json!({"source":"finance-server", "coverage":"complete",
            "read_at":"2026-11-26T02:00:00Z", "data":{"items":[{"book":"supplier","currency":"CNY","unapplied_minor":"0"}]}});
        let org = Uuid::new_v4();
        assert!(check_result(&plan.calls[0], &response, None, org, plan.intent).is_err());
        response["data"]["items"][0]["unapplied_minor"] = json!("7200");
        assert!(check_result(&plan.calls[0], &response, None, org, plan.intent).is_ok());
        let cutoff = "2026-11-22T01:54:32.123456Z";
        let historic = window_plan(&format!("截至 {cutoff} 的应付款"), None, Filters::default());
        assert_eq!(historic.calls[0].args["as_of"], cutoff);
        let mut continued = window_plan(
            &format!("截至 {cutoff} 呢"),
            Some(&plan),
            Filters::default(),
        );
        continued.filter_outstanding("截至截止日呢", Some(&plan));
        assert_eq!(continued.calls[0].args["outstanding"], true);
        assert_eq!(continued.calls[0].args["as_of"], cutoff);
        let mut all = window_plan("改查全部应付款", Some(&plan), Filters::default());
        all.filter_outstanding("改查全部应付款", Some(&plan));
        assert!(all.calls[0].args.get("outstanding").is_none());
        let now = window_plan("当前应付款", None, Filters::default());
        assert!(now.calls[0].args.get("as_of").is_none());
    }

    #[test]
    fn model_selects_a_statistic_and_followups_keep_the_finance_scope() {
        let scopes = ["finance.items.read".into()];
        let partner = Uuid::new_v4();
        let org = Uuid::new_v4();
        let text = "我需要未核销应付款总额";
        let mut plan = window_plan(text, None, Filters::default());
        let sum =
            serde_json::from_value(json!({"operation":"sum","metric":"payables_balance"})).unwrap();
        analysis::apply(&mut plan, Some(&sum), None, &scopes);
        let call = &plan.calls[0];
        assert_eq!(
            call.args,
            json!({"book":"supplier","outstanding":true,"direction":"credit",
            "aggregate":{"operation":"sum","field":"unapplied_minor"}})
        );
        assert!(call.tool.validate(&call.args).is_ok());
        let mut result = json!({"source":"finance-server","read_at":"2026-11-22T15:59:00Z","coverage":"complete",
            "data":{"mode":"realtime","scope":call.args,"summary":{"currency":"CNY","value":"2340","item_count":26}}});
        let (evidence, facts, missing) =
            check_result(call, &result, None, org, plan.intent).unwrap();
        let answer = Answer::render(facts, &[evidence.clone()], missing);
        assert_eq!(answer.text, "未核销应付款总额：23.40元");
        assert!(evidence.current_cost(&result, org).is_ok());
        result["data"]["summary"]["item_count"] = json!(25);
        assert!(evidence.current_cost(&result, org).is_err());
        result["coverage"] = json!("partial");
        let (_, facts, missing) = check_result(call, &result, None, org, plan.intent).unwrap();
        assert!(facts.is_empty() && !missing.is_empty());

        let text = format!("截至 2026-11-21 的往来单位 {partner} 应付款");
        let mut prior = window_plan(&text, None, Filters::default());
        analysis::apply(&mut prior, Some(&sum), None, &scopes);
        let mut next = window_plan("刚才这些一共有几笔呢", Some(&prior), Filters::default());
        let count = serde_json::from_value(json!({"operation":"count"})).unwrap();
        analysis::apply(&mut next, Some(&count), Some(&prior), &scopes);
        assert_eq!(next.calls[0].args["aggregate"]["operation"], "count");
        assert_eq!(next.calls[0].args["partner_id"], json!(partner));
        assert!(next.calls[0].args["as_of"].is_string());
        assert_eq!(next.calls[0].args["as_of"], prior.calls[0].args["as_of"]);

        let mut disallowed = window_plan("应收款", None, Filters::default());
        analysis::apply(&mut disallowed, Some(&sum), None, &scopes);
        assert!(disallowed.clarification.is_some());
        assert!(disallowed.calls[0].args.get("aggregate").is_none());
    }

    #[test]
    fn finance_total_to_detail_followups_preserve_scope_across_turns() {
        use crate::model::{IntentDecision, IntentOutput};
        let scopes = ["finance.items.read".into()];
        let partner = Uuid::new_v4();
        for (business, intent, metric, book, direction) in [
            (
                "应付款",
                Intent::Payables,
                "payables_balance",
                "supplier",
                "credit",
            ),
            (
                "应收款",
                Intent::Receivables,
                "receivables_balance",
                "customer",
                "debit",
            ),
        ] {
            let question = format!("截至 2026-11-21 的往来单位 {partner} 未核销{business}总额");
            let mut previous = window_plan(&question, None, Filters::default());
            let sum = serde_json::from_value(json!({"operation":"sum","metric":metric})).unwrap();
            analysis::apply(&mut previous, Some(&sum), None, &scopes);
            let cutoff = previous.calls[0].args["as_of"].clone();
            assert!(cutoff.is_string());
            assert_eq!(previous.calls[0].args["aggregate"]["operation"], "sum");

            for (index, (question, response)) in [
                ("给我一个列表", json!({"intent":intent,"followup":true,"analysis":{"operation":"detail","metric":metric}})),
                ("请看明细。", json!({"intent":"continue_query","analysis":{"operation":"detail"}})),
                ("把刚才的结果展开成明细", json!({"intent":"continue_query","analysis":{"operation":"detail","metric":metric}})),
                ("列表呢？", json!({"intent":intent,"followup":true,"analysis":{"operation":"detail"}})),
                ("帮我列一下，只看往来单位", json!({"intent":intent,"followup":true,"analysis":{"operation":"detail"}})),
            ].into_iter().enumerate() {
                // Round-trip previous turns as the Worker reads them from the database.
                previous = serde_json::from_value(serde_json::to_value(previous).unwrap()).unwrap();
                let input: Input = serde_json::from_value(json!({"text":question})).unwrap();
                let output: IntentOutput = serde_json::from_value(response).unwrap();
                let output = output.resolve_followup(&input, Some(&previous));
                assert!(output.is_continuation(), "{question}");
                let inferred = match output.intent {
                    Some(IntentDecision::Business(value)) => Some(value),
                    _ => None,
                };
                let mut next = plan_query(&input, Some(&previous), inferred, Calendar {
                    received_at: "2026-11-22T15:59:00Z".parse().unwrap(),
                    timezone: chrono_tz::Asia::Shanghai,
                    week: Weekday::Mon,
                    turn: index as i64 + 2,
                    revision: 1,
                    previous_accounting_period: None,
                }, None, true);
                next.filter_outstanding(question, Some(&previous));
                analysis::apply(&mut next, output.analysis.as_ref(), Some(&previous), &scopes);
                assert!(next.uses_previous);
                assert_eq!(next.intent, Some(intent));
                assert!(next.clarification.is_none(), "{question}: {:?}", next.clarification);
                assert!(next.analysis.is_none());
                assert_eq!(next.calls.len(), 1);
                assert_eq!(next.calls[0].args, json!({"book":book,"direction":direction,
                    "partner_id":partner,"as_of":cutoff,"outstanding":true,"limit":25}));
                assert!(next.calls[0].tool.validate(&next.calls[0].args).is_ok());
                previous = next;
            }
        }
    }

    #[test]
    fn detail_accepts_a_valid_metric_and_checks_intent_and_permission() {
        let scopes = ["finance.items.read".into()];
        let detail =
            serde_json::from_value(json!({"operation":"detail","metric":"receivables_balance"}))
                .unwrap();
        let mut plan = window_plan("未核销应收款详细列表", None, Filters::default());
        analysis::apply(&mut plan, Some(&detail), None, &scopes);
        assert!(plan.clarification.is_none());
        assert!(plan.analysis.is_none());
        assert_eq!(
            plan.calls[0].args,
            json!({"book":"customer","direction":"debit","outstanding":true,"limit":25})
        );
        let text = "改查全部应收款明细";
        let mut all = window_plan(text, Some(&plan), Filters::default());
        all.filter_outstanding(text, Some(&plan));
        analysis::apply(&mut all, Some(&detail), Some(&plan), &scopes);
        assert!(all.clarification.is_none());
        assert!(all.calls[0].args.get("outstanding").is_none());
        for (text, scopes) in [("应付款", scopes.as_slice()), ("应收款", &[][..])] {
            let mut plan = window_plan(text, None, Filters::default());
            analysis::apply(&mut plan, Some(&detail), None, scopes);
            assert!(plan.clarification.is_some());
        }
        let unknown =
            serde_json::from_value(json!({"operation":"detail","metric":"unknown"})).unwrap();
        analysis::apply(&mut plan, Some(&unknown), None, &scopes);
        assert!(plan.clarification.is_some());
    }
}
