use super::*;
use crate::turn::{inventory_scope_input, new_task_question};

#[test]
fn inherited_inventory_scope_is_not_parsed_as_a_new_warehouse_name() {
    let warehouse = Uuid::new_v4();
    let product = Uuid::new_v4();
    let input: Input = serde_json::from_value(json!({
        "text": "同一仓库和商品，只看昨天的净报损。"
    }))
    .unwrap();
    let mut plan = Plan::empty(
        Some(Intent::Loss),
        Filters {
            warehouse_ids: vec![warehouse],
            sku_ids: vec![product],
            ..Filters::default()
        },
    );
    plan.uses_previous = true;
    plan.bind_inventory(&input, false);
    assert!(plan.clarification.is_none());
    assert_eq!(plan.filters.warehouse_ids, [warehouse]);
    assert_eq!(plan.filters.sku_ids, [product]);
}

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
        pending.awaiting_inventory_metric && pending.intent.is_none() && pending.calls.is_empty()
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
fn metric_reply_merges_scope_changes_with_a_legacy_plan_and_keeps_their_origins() {
    let warehouse = Uuid::new_v4();
    let pending = window_plan(
        "看看纯牛奶上周的情况",
        None,
        Filters {
            warehouse_ids: vec![warehouse],
            ..Default::default()
        },
    );
    assert!(pending.awaiting_inventory_metric && pending.lookup.is_some());
    let mut saved = serde_json::to_value(&pending).unwrap();
    saved.as_object_mut().unwrap().remove("condition_sources");
    let saved: Plan = serde_json::from_value(saved).unwrap();
    let mut reply = window_plan(
        "净报损，取消商品筛选，按仓库拆开",
        Some(&saved),
        Filters {
            warehouse_ids: vec![Uuid::new_v4()],
            ..Default::default()
        },
    );
    let base = Uuid::new_v4();
    reply.bind_task(Uuid::new_v4(), Some((base, &saved)));
    assert_eq!(reply.window, saved.window);
    assert!(reply.lookup.is_none());
    assert_eq!(reply.calls[0].args["warehouse_ids"], json!([warehouse]));
    assert!(reply.calls[0].args.get("sku_ids").is_none() && reply.filters.clear_sku_filter);
    assert_eq!(reply.calls[0].args["group_by"], "warehouse");
    assert_eq!(
        reply.condition_sources[&Condition::Warehouse],
        Source::Inherited { run_id: Some(base) }
    );
    assert_eq!(
        reply.condition_sources[&Condition::Window],
        Source::Inherited { run_id: Some(base) }
    );
    assert_eq!(
        reply.condition_sources[&Condition::Product],
        Source::Message
    );
    assert_eq!(
        reply.condition_sources[&Condition::Grouping],
        Source::Message
    );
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
        call.args["warehouse_ids"] == json!([replacement]) && call.args["sku_ids"] == json!([sku])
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
        serde_json::from_value(json!({"operation":"sum","metric":"inventory_loss_value"})).unwrap();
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
    assert!(
        answer
            .text
            .starts_with("截至 2026-11-01 01:15:00.123456 -08:00（截止不含，America/Los_Angeles）")
    );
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
    let (evidence, facts, gaps) = check_result(&call, &receipt, Some(&window), org, None).unwrap();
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
    plan.filter_outstanding(finance_status_change("未核销的应付款"), None);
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
    continued.filter_outstanding(finance_status_change("截至截止日呢"), Some(&plan));
    assert_eq!(continued.calls[0].args["outstanding"], true);
    assert_eq!(continued.calls[0].args["as_of"], cutoff);
    let mut all = window_plan("改查全部应付款", Some(&plan), Filters::default());
    all.filter_outstanding(finance_status_change("改查全部应付款"), Some(&plan));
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
    let (evidence, facts, missing) = check_result(call, &result, None, org, plan.intent).unwrap();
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
            next.filter_outstanding(finance_status_change(question), Some(&previous));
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
    all.filter_outstanding(finance_status_change(text), Some(&plan));
    analysis::apply(&mut all, Some(&detail), Some(&plan), &scopes);
    assert!(all.clarification.is_none());
    assert!(all.calls[0].args.get("outstanding").is_none());
    for (text, scopes) in [("应付款", scopes.as_slice()), ("应收款", &[][..])] {
        let mut plan = window_plan(text, None, Filters::default());
        analysis::apply(&mut plan, Some(&detail), None, scopes);
        assert!(plan.clarification.is_some());
    }
    let unknown = serde_json::from_value(json!({"operation":"detail","metric":"unknown"})).unwrap();
    analysis::apply(&mut plan, Some(&unknown), None, &scopes);
    assert!(plan.clarification.is_some());
}
