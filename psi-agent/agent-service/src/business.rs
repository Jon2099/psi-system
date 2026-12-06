pub(crate) mod analysis;
mod classify;
pub mod conditions;
mod evidence;
pub mod execution;
pub(crate) mod explanation;
mod plan;
mod planning;
mod tools;

use classify::{
    NAMED_FILTER, PURCHASE_DOC_NO, SPOKEN_INVENTORY, SPOKEN_TOPIC, asks_stock_availability,
    product_name, purchase_and_own_account,
};
pub use classify::{classify, continues_inventory_metric, inventory_topic, is_followup};
pub(crate) use classify::{finance_status_change, input_ids, same_inventory_scope_query};
pub use evidence::check_result;
pub(crate) use evidence::{INVENTORY_COST_GAP, check_planned_result};
pub(crate) use planning::plan_query;
pub use planning::{Calendar, plan};
pub use tools::{Tool, known_scope};

use crate::error::Error;
use chrono::{DateTime, Utc, Weekday};
use chrono_tz::Tz;
use conditions::{Condition, ConditionSources, Source};
use psi_agent_framework::time::{
    AccountingPeriod, Resolution, Window, compare, resolve, resolve_cutoff,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
use uuid::Uuid;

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
    if removed {
        // A scope clause can follow a short metric reply ("净报损，取消商品筛选").
        let question = incoming.text.trim_end_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '，' | ',' | '；' | ';')
        });
        if question.is_empty() {
            incoming.text = "继续".into();
        } else {
            incoming.text.truncate(question.len());
        }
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
    pub(crate) fn has_verified_time_scope(&self) -> bool {
        self.evidence.iter().any(|item| {
            item.get("window").is_some_and(Value::is_object)
                || item.get("cutoff").is_some_and(Value::is_object)
        })
    }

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
mod tests;
