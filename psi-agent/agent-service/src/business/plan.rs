use super::*;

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

    pub fn filter_outstanding(&mut self, outstanding: Option<bool>, prior: Option<&Self>) {
        let inherits = self.uses_previous
            && prior.is_some_and(|prior| {
                prior.intent == self.intent
                    && prior.calls.iter().any(|call| {
                        call.tool == Tool::FinanceOpenItems && call.args["outstanding"] == true
                    })
            });
        let outstanding = outstanding.unwrap_or(inherits);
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

    pub(crate) fn require_supported_followup(
        &mut self,
        text: &str,
        outstanding: Option<bool>,
        unsupported: bool,
    ) {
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
                    && outstanding.is_none()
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
            direct_reply: None,
            choose_warehouse: false,
            awaiting_inventory_metric: false,
            catalogue_confirmation: None,
            catalogue_pair: None,
            loss_details: None,
            missing: vec![],
        }
    }

    pub(crate) fn direct(filters: Filters, reply: DirectReply) -> Self {
        let mut plan = Self::empty(None, filters);
        plan.direct_reply = Some(reply);
        plan
    }

    pub(crate) fn into_direct_guidance(mut self, contract: i16) -> Self {
        if contract >= crate::db::TURN_EXECUTION_CONTRACT
            && let Some(text) = self.clarification.take()
        {
            self.direct_reply = Some(DirectReply::Guidance(text));
        }
        self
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

    pub fn history_clarification(filters: Filters, offers: Vec<HistoryOffer>) -> Self {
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

    pub(super) fn clarification(&mut self, text: &str) {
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
    pub(super) fn call(&mut self, tool: Tool, args: Value) {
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

    pub(super) fn catalogue_target(&self, kind: CatalogueKind) -> Option<CatalogueTarget> {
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

    pub(super) fn inherit_unresolved_catalogue(&mut self, previous: &Self) {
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

    pub(super) fn inherit_catalogue_targets(&mut self, previous: &Self) {
        let pending = |kind| {
            self.catalogue_target(kind)
                .or_else(|| previous.catalogue_target(kind))
        };
        let warehouse = self
            .filters
            .warehouse_scope()
            .is_none()
            .then(|| pending(CatalogueKind::Warehouse))
            .flatten();
        let product = self
            .filters
            .product_scope()
            .is_none()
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

    pub(super) fn bind_purchase_cutoff(
        &mut self,
        text: &str,
        calendar: Calendar,
    ) -> Result<(), &'static str> {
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

    pub(super) fn purchase_order_call(&mut self, id: Uuid) {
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

    pub(super) fn bind_inventory(&mut self, input: &Input, choosing: bool) {
        let input_text = input.text.trim();
        let repeated_scope = self
            .uses_previous
            .then(|| same_inventory_scope_query(input_text))
            .flatten();
        let input_text = repeated_scope.unwrap_or(input_text);
        let explicit_warehouse = input.context.warehouse_scope().is_some()
            || repeated_scope.is_some() && self.filters.warehouse_scope().is_some();
        let explicit_sku = input.context.product_scope().is_some()
            || repeated_scope.is_some() && self.filters.product_scope().is_some();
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
        if choosing && self.filters.warehouse_scope().is_none() && warehouse_name.is_none() {
            self.require_warehouse_choice();
            return;
        }
        if self.filters.product_scope().is_none()
            && sku_name.is_none()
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

    pub(super) fn build_inventory_calls(&mut self) {
        self.mark_inventory_scope(Source::Default);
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
