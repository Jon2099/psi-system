//! Interpret a message before the worker reads history or builds a business plan.
use crate::{
    business::{
        self, Call, DirectReply, Input, Intent, InventoryGrouping, LossDetailRequest, Plan,
        ReferenceKind, Tool,
    },
    db,
    error::Error,
    model::{AccountField, AssistantIntent, IntentDecision, IntentOutput},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::json;
use std::sync::LazyLock;
use uuid::Uuid;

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

pub enum RecallTarget {
    Recent(&'static [Intent]),
    Turn(i64),
    Run(Uuid),
}

pub(crate) const INVENTORY: &[Intent] = &[Intent::Inventory, Intent::InventoryAndLoss];
pub(crate) const LOSS: &[Intent] = &[Intent::Loss, Intent::InventoryAndLoss];
pub(crate) const ALL: &[Intent] = &[Intent::Inventory, Intent::Loss, Intent::InventoryAndLoss];

static TURN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第\s*([1-9][0-9]{0,18})\s*轮(?:查询)?$").unwrap());

fn trim_request(text: &str) -> &str {
    let text = text
        .trim()
        .trim_end_matches(['。', '！', '!', '？', '?'])
        .trim();
    text.strip_prefix('请').unwrap_or(text).trim()
}

pub fn choice_turn(text: &str) -> Option<i64> {
    let text = trim_request(text);
    let text = text
        .strip_prefix("我选")
        .or_else(|| text.strip_prefix('选'))
        .unwrap_or(text)
        .trim();
    TURN.captures(text)?.get(1)?.as_str().parse().ok()
}

pub fn target(text: &str) -> Option<RecallTarget> {
    let text = trim_request(text);
    if let Some(turn) = ["回到", "继续", "沿用", "重查"]
        .into_iter()
        .find_map(|prefix| text.strip_prefix(prefix).and_then(choice_turn))
    {
        return Some(RecallTarget::Turn(turn));
    }
    let intents = match text {
        "还是之前那个" | "还是之前那次" | "回到之前的查询" | "继续之前的查询" => {
            ALL
        }
        "回到之前的库存查询" | "继续之前的库存查询" => INVENTORY,
        "回到之前的报损查询" | "继续之前的报损查询" => LOSS,
        _ => return None,
    };
    Some(RecallTarget::Recent(intents))
}

#[derive(Deserialize)]
pub(crate) struct TaskBoundary {
    start_new_task: bool,
    text: Option<String>,
}

impl TaskBoundary {
    pub(crate) fn starts_task(&self) -> bool {
        self.start_new_task
            || self
                .text
                .as_deref()
                .is_some_and(|text| new_task_question(text).is_some())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LexicalTopic {
    pub(crate) intent: Option<Intent>,
    pub(crate) inventory_topic: bool,
    outstanding: Option<bool>,
}

impl LexicalTopic {
    pub(crate) fn new(input: &Input) -> Self {
        Self {
            intent: business::classify(&input.text),
            inventory_topic: business::inventory_topic(&input.text),
            outstanding: business::finance_status_change(&input.text),
        }
    }
}

pub(crate) fn operational_reply(input: &Input, contract: i16) -> Option<DirectReply> {
    if contract < db::PURCHASE_PAYMENT_ENTRY_CONTRACT {
        return None;
    }
    if business::is_receipt_posting_request(&input.text) {
        return Some(DirectReply::ReceiptPosting);
    }
    if input.resume_from_run_id.is_some() || !business::is_purchase_payment_request(&input.text) {
        return None;
    }
    let order = input
        .context
        .reference
        .as_ref()
        .filter(|reference| {
            reference.kind == ReferenceKind::PurchaseOrder && !reference.id.is_nil()
        })
        .map(|reference| reference.id);
    Some(DirectReply::PurchasePayment(order))
}

pub(crate) struct PreparedTurn {
    pub(crate) input: Input,
    pub(crate) lexical: LexicalTopic,
    pub(crate) direct_resume: bool,
    pub(crate) loss_request: Option<LossDetailRequest>,
    pub(crate) recall: Option<RecallTarget>,
    pub(crate) history_choice: Option<i64>,
}

impl PreparedTurn {
    pub(crate) fn new(original: &Input, contract: i16) -> Self {
        let mut input = original.clone();
        if contract >= db::TASK_VERSION_CONTRACT
            && let Some(text) = new_task_question(&input.text)
        {
            input.text = text.to_owned();
            input.start_new_task = true;
        }
        if contract >= db::INVENTORY_FOLLOWUP_CONTRACT {
            input = inventory_scope_input(&input, contract >= db::INVENTORY_GROUPING_CONTRACT);
        }
        let direct_resume = input.resume_from_run_id.is_some()
            && matches!(
                input.text.trim(),
                "沿用这一轮查询" | "按仓库拆开" | "看合计"
            );
        let loss_request = (contract >= db::LOSS_DETAILS_CONTRACT)
            .then(|| LossDetailRequest::parse(&input.text))
            .flatten();
        let recall = if contract >= db::HISTORY_RECALL_CONTRACT
            && !input.start_new_task
            && input.reply_to_run_id.is_none()
            && input.resume_from_run_id.is_none()
            && input.context.reference.is_none()
            && input.context.payment_statement.is_none()
        {
            target(&input.text)
        } else {
            None
        };
        let lexical = LexicalTopic::new(&input);
        let history_choice = choice_turn(&input.text);
        Self {
            input,
            lexical,
            direct_resume,
            loss_request,
            recall,
            history_choice,
        }
    }

    pub(crate) fn uses_classifier(&self, configured: bool) -> bool {
        configured
            && !self.input.text.trim().is_empty()
            && !self.direct_resume
            && self.input.reply_to_run_id.is_none()
            && self.loss_request.is_none()
    }

    pub(crate) fn looks_up_previous(&self, contract: i16) -> bool {
        contract >= db::ANALYSIS_CONTRACT
            && !self.input.start_new_task
            && self.input.reply_to_run_id.is_none()
            && self.input.resume_from_run_id.is_none()
            && self.loss_request.is_none()
            && self.input.context.payment_statement.is_none()
    }
}

pub(crate) struct Decision {
    pub(crate) output: IntentOutput,
    pub(crate) assistant: Option<AssistantIntent>,
    pub(crate) continue_confirmed: bool,
    pub(crate) resume_from: Option<Uuid>,
}

pub(crate) fn interpret(
    turn: &PreparedTurn,
    prior: Option<&Plan>,
    output: IntentOutput,
    contract: i16,
) -> Decision {
    let output = if contract >= db::ANALYSIS_CONTRACT {
        output.normalize_followup(&turn.input, prior, turn.lexical)
    } else {
        output
    };
    let assistant = match output.intent {
        Some(IntentDecision::Assistant(intent)) => Some(intent),
        _ => None,
    };
    let continue_confirmed =
        !turn.input.start_new_task && (turn.direct_resume || output.is_continuation());
    let resume_from = turn.input.resume_from_run_id.filter(|_| continue_confirmed);
    Decision {
        output,
        assistant,
        continue_confirmed,
        resume_from,
    }
}

impl IntentOutput {
    #[cfg(test)]
    pub(crate) fn resolve_followup(self, input: &Input, prior: Option<&Plan>) -> Self {
        self.normalize_followup(input, prior, LexicalTopic::new(input))
    }

    fn normalize_followup(
        mut self,
        input: &Input,
        prior: Option<&Plan>,
        lexical: LexicalTopic,
    ) -> Self {
        let inventory_scope_topic = (input.context.reference.is_none()
            && prior.is_some_and(|plan| plan.intent.is_some_and(Intent::inventory)))
        .then(|| business::same_inventory_scope_query(&input.text))
        .flatten()
        .and_then(business::classify)
        .filter(|intent| intent.inventory())
        .filter(|_| {
            matches!(
                self.intent,
                None | Some(IntentDecision::Assistant(AssistantIntent::ContinueQuery))
            ) || matches!(self.intent, Some(IntentDecision::Business(intent)) if intent.inventory())
        });
        let inherits_batch = matches!(
            self.intent,
            Some(IntentDecision::Business(Intent::Lot | Intent::RecallReason))
        ) && input.context.reference.is_none()
            && input.resume_from_run_id.is_none()
            && business::input_ids(&input.text).is_empty()
            && prior.is_some_and(|plan| {
                plan.intent.map(IntentDecision::Business) == self.intent
                    && plan
                        .filters
                        .reference
                        .as_ref()
                        .is_some_and(|reference| reference.kind == ReferenceKind::Lot)
            });
        if input.start_new_task
            || self.followup == Some(false) && !inherits_batch && inventory_scope_topic.is_none()
            || input.context.payment_statement.is_some()
            || matches!(self.intent, Some(IntentDecision::Assistant(intent))
                if intent != AssistantIntent::ContinueQuery)
        {
            if self.intent == Some(IntentDecision::Assistant(AssistantIntent::ContinueQuery)) {
                self.intent = None;
            }
            self.followup = Some(false);
            return self;
        }
        let Some(intent) = prior.and_then(|plan| plan.intent) else {
            if input.context.reference.is_some()
                && self.followup == Some(true)
                && matches!(self.intent, Some(IntentDecision::Business(_)))
            {
                self.followup = Some(false);
            }
            return self;
        };
        if !self.is_continuation() && !inherits_batch && inventory_scope_topic.is_none() {
            return self;
        }
        let compatible =
            |candidate: Intent| candidate == intent || intent.inventory() && candidate.inventory();
        if matches!(self.intent, Some(IntentDecision::Business(candidate)) if !compatible(candidate))
        {
            self.followup = Some(false);
            return self;
        }
        let outstanding = lexical.outstanding;
        let has_account_fields = self.intent == Some(IntentDecision::Business(Intent::Account))
            && self
                .account_fields
                .as_ref()
                .is_some_and(|fields| !fields.is_empty());
        let topic = (!has_account_fields)
            .then(|| lexical.intent)
            .flatten()
            .filter(|candidate| {
                !(*candidate == Intent::Allocation
                && matches!(intent, Intent::Receivables | Intent::Payables)
                && outstanding.is_some())
                // The coarse lexical fallback classifies all recall questions as lot traces.
                && !(intent == Intent::RecallReason && *candidate == Intent::Lot)
            });
        if topic.is_some_and(|candidate| !compatible(candidate)) {
            self.intent = topic.map(IntentDecision::Business);
            self.followup = Some(false);
            self.analysis = None;
            return self;
        }
        let inventory_intent = match self.intent {
            Some(IntentDecision::Business(candidate))
                if intent.inventory() && candidate.inventory() =>
            {
                Some(candidate)
            }
            _ => topic.filter(|candidate| intent.inventory() && candidate.inventory()),
        };
        self.intent = Some(IntentDecision::Business(
            inventory_scope_topic.or(inventory_intent).unwrap_or(intent),
        ));
        self.followup = Some(true);
        self
    }
}

pub(crate) struct BusinessIntent<'a> {
    pub(crate) output: &'a IntentOutput,
    pub(crate) lexical: LexicalTopic,
    pub(crate) continue_confirmed: bool,
}

pub(crate) fn plan_business_query(
    contract: i16,
    input: &Input,
    prior: Option<&Plan>,
    interpretation: BusinessIntent<'_>,
    calendar: business::Calendar,
    warehouse: Option<Uuid>,
    scopes: &[String],
) -> Plan {
    let BusinessIntent {
        output,
        lexical,
        continue_confirmed,
    } = interpretation;
    let inferred = match output.intent {
        Some(IntentDecision::Business(intent)) => Some(intent),
        _ => None,
    };
    let mut plan = business::plan_interpreted_query(
        input,
        prior,
        inferred,
        lexical,
        calendar,
        warehouse,
        continue_confirmed,
    );
    if contract >= db::BUSINESS_EXPLANATION_CONTRACT
        && plan.intent == Some(Intent::Account)
        && plan
            .calls
            .iter()
            .any(|call| call.tool == Tool::AccountSelfStatus)
    {
        let fields = output
            .account_fields
            .as_deref()
            .filter(|fields| !fields.is_empty());
        let prior = prior.filter(|plan| continue_confirmed && plan.intent == Some(Intent::Account));
        let status = fields.map_or_else(
            || {
                prior.is_none_or(|plan| {
                    plan.calls
                        .iter()
                        .any(|call| call.tool == Tool::AccountSelfStatus)
                })
            },
            |fields| fields.contains(&AccountField::Status),
        );
        let roles = fields.map_or_else(
            || {
                prior.is_some_and(|plan| {
                    plan.calls.iter().any(|call| call.tool.reads_organization())
                })
            },
            |fields| fields.contains(&AccountField::OrganizationRoles),
        );
        if roles {
            if !status {
                plan.calls.clear();
            }
            for tool in [Tool::PsiSelfOrganization, Tool::FinanceSelfOrganization] {
                if tool.delegated_scopes(scopes).is_some() {
                    plan.calls.push(Call {
                        tool,
                        args: json!({}),
                    });
                } else {
                    plan.missing
                        .push(business::source_gap(tool, &Error::Forbidden));
                }
            }
        }
    }
    if contract >= db::OUTSTANDING_ITEMS_CONTRACT {
        plan.filter_outstanding(lexical.outstanding, prior);
    }
    if contract >= db::ANALYSIS_CONTRACT {
        business::analysis::apply(&mut plan, output.analysis.as_ref(), prior, scopes);
        if continue_confirmed || output.unsupported_conditions {
            plan.require_supported_followup(
                &input.text,
                lexical.outstanding,
                output.unsupported_conditions,
            );
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::business::Filters;

    fn prepare(text: &str) -> PreparedTurn {
        let input = serde_json::from_value(json!({"text":text})).unwrap();
        PreparedTurn::new(&input, db::CURRENT_CONTRACT)
    }

    #[test]
    fn task_commands_share_the_stored_boundary_rules() {
        for (text, start, rewritten) in [
            ("请另查今天库存", true, "今天库存"),
            ("换个问题：查应收款", true, "查应收款"),
            ("换个问题了吗", false, "换个问题了吗"),
            ("查商品「另查」的库存", false, "查商品「另查」的库存"),
        ] {
            let turn = prepare(text);
            let boundary: TaskBoundary =
                serde_json::from_value(json!({"start_new_task":false,"text":text})).unwrap();
            assert_eq!(turn.input.start_new_task, start, "{text}");
            assert_eq!(boundary.starts_task(), start, "{text}");
            assert_eq!(turn.input.text, rewritten);
        }
    }

    #[test]
    fn interpretation_distinguishes_continuing_reopening_and_clarification() {
        let prior = Plan::empty(Some(Intent::Payables), Filters::default());
        for (text, follows) in [
            ("帮我列一下具体明细", true),
            ("只看未核销的", true),
            ("另查今天的库存", false),
        ] {
            let command = prepare(text);
            let result = interpret(
                &command,
                Some(&prior),
                IntentOutput {
                    followup: Some(true),
                    ..Default::default()
                },
                db::CURRENT_CONTRACT,
            );
            assert_eq!(result.continue_confirmed, follows, "{text}");
        }
        let turn = prepare("请回到第 12 轮。");
        assert!(matches!(turn.recall, Some(RecallTarget::Turn(12))));
        assert_eq!(prepare("我选第 12 轮").history_choice, Some(12));
        let mut reply = prepare("选期末库存");
        reply.input.reply_to_run_id = Some(Uuid::now_v7());
        assert!(!reply.uses_classifier(true));
    }

    #[test]
    fn a_fixed_reply_survives_checkpoint_round_trip_without_tool_calls() {
        for (text, expected) in [
            ("给供应商付款", business::Answer::purchase_payment(None)),
            ("请办理收货过账", business::Answer::receipt_posting()),
        ] {
            let turn = prepare(text);
            let reply = operational_reply(&turn.input, db::CURRENT_CONTRACT).unwrap();
            let checkpoint = Plan::direct(turn.input.context, reply);
            let restored: Plan =
                serde_json::from_value(serde_json::to_value(checkpoint).unwrap()).unwrap();
            assert!(restored.calls.is_empty() && restored.lookup.is_none());
            let answer = restored.direct_reply.unwrap().answer();
            assert_eq!(
                serde_json::to_value(answer).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
        }
        let status = prepare("给供应商付款了吗？");
        assert!(operational_reply(&status.input, db::CURRENT_CONTRACT).is_none());
    }
}
