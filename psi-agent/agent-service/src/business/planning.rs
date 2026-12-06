use super::*;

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
    pub(super) fn pin(self, mut window: Window) -> Window {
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
    plan_interpreted_query(
        input,
        prior,
        inferred,
        crate::turn::LexicalTopic::new(input),
        calendar,
        default_warehouse,
        continue_confirmed,
    )
}

pub(crate) fn plan_interpreted_query(
    input: &Input,
    prior: Option<&Plan>,
    inferred: Option<Intent>,
    lexical: crate::turn::LexicalTopic,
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
        lexical.intent
    };
    let new_topic = !continue_confirmed
        && classified.is_none()
        && input.context.reference.is_none()
        && input.resume_from_run_id.is_none()
        && lexical.inventory_topic;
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
    // A metric reply answers the pending question. The UI can still carry unrelated
    // selections; only explicit scope removals and grouping apply to that original query.
    let mut filters = if pending_metric.is_some() {
        Filters {
            clear_warehouse_filter: input.context.clear_warehouse_filter,
            clear_sku_filter: input.context.clear_sku_filter,
            inventory_grouping: input.context.inventory_grouping,
            ..Filters::default()
        }
    } else {
        input.context.clone()
    };
    let filter_base = pending_metric.or(inherited);
    let sources = filters.inherit(filter_base.map(|previous| &previous.filters), None);
    let mut plan = Plan::empty(intent, filters);
    plan.uses_previous = inherited.is_some() || pending_metric.is_some();
    plan.condition_sources = sources;
    if follows_sales
        && plan.filters.reference.is_none()
        && let Some(id) = previous_sales_order
    {
        plan.filters.reference = Some(Reference {
            kind: ReferenceKind::SalesOrder,
            id,
        });
        plan.mark(Condition::Reference, Source::inherited());
    }
    if intent.is_some_and(Intent::inventory)
        && inherited.is_some_and(|previous| {
            previous.calls.iter().any(|call| {
                matches!(
                    call.tool,
                    Tool::InventoryPeriodSummary | Tool::InventoryEvidencePage
                )
            })
        })
    {
        // A completed stock query also established its unrestricted scope and total grouping.
        plan.mark_inventory_scope(Source::inherited());
    }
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
        if let Some(statement) = &previous.filters.payment_statement {
            plan.filters.payment_statement = Some(statement.clone());
            plan.mark(Condition::PaymentStatement, Source::inherited());
        }
        plan.window = previous.window.clone();
        plan.comparison = previous.comparison.clone();
        if plan.window.is_some() {
            plan.mark(Condition::Window, Source::inherited());
        }
        if plan.comparison.is_some() {
            plan.mark(Condition::Comparison, Source::inherited());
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
            plan.apply_warehouse_preference(default_warehouse);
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
        if !choosing
            && !pending_warehouse
            && (inherited.is_none() || plan.filters.inventory_grouping.is_none())
        {
            plan.apply_warehouse_preference(default_warehouse);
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
