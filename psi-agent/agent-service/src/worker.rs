use crate::{
    api::Error,
    auth::{Credential, fingerprint},
    business::{
        self, Answer, Call, Candidate, CatalogueConfirmation, CatalogueKind, CataloguePair,
        Evidence, Input, Intent, LossDetailRequest, LossDetails, Plan, Tool,
        execution::ToolReceipt,
    },
    db::{self, Run},
    gateway::{AvailableTools, WorkerTools},
    history::{History, Visibility},
    model::{AssistantIntent, IntentDecision, Models},
    policy::{Policy, Review as PolicyReview},
    recall::{self, Target as RecallTarget},
    setting,
    tool_ledger::{self, Position, Start},
    transport::{Tls, https},
    vault::Claim,
};
use account_delegation_client::{AdmissionOperation, DelegationClient};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc, Weekday};
use psi_agent_framework::{
    BatchError, Deadline, ToolPort,
    clarification::{self, Clarification},
    recall as version_recall,
    time::AccountingPeriod,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json as DbJson};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore},
    task::JoinSet,
};
use uuid::Uuid;

const DRAIN_LIMIT: Duration = Duration::from_secs(20);
const LEASE_HEARTBEAT: Duration = Duration::from_secs(4);

#[derive(Clone)]
struct Worker {
    db: PgPool,
    tools: WorkerTools,
    models: Models,
    context_cache: crate::context_cache::ContextCache,
    vault: Url,
    policy: Policy,
    reads: Arc<Semaphore>,
}

#[derive(sqlx::FromRow)]
struct PreviousTurn {
    id: Uuid,
    is_clarification: bool,
    received_at: DateTime<Utc>,
    turn_seq: i64,
    timezone: String,
    week_start: i16,
    calendar_revision: i64,
    previous_accounting_period: Option<DbJson<AccountingPeriod>>,
    history_revision: i64,
    input: Option<DbJson<Input>>,
    plan: Option<DbJson<Plan>>,
    answer: Option<DbJson<Answer>>,
}

struct PlanRevision {
    history: i64,
    policy: i64,
    conflict: &'static str,
}

#[derive(Serialize, Deserialize)]
pub struct Review {
    pub credential: Credential,
    pub run: Uuid,
    pub evidence_id: Uuid,
    pub read_id: Uuid,
    pub tool: Tool,
    pub args: Value,
}

impl Review {
    pub fn operation(&self) -> AdmissionOperation {
        let membership = self.tool.reads_organization();
        AdmissionOperation {
            purpose: if membership {
                "organization_read"
            } else {
                "evidence_read"
            }
            .into(),
            run_id: self.run.to_string(),
            evidence_id: if membership {
                String::new()
            } else {
                self.evidence_id.to_string()
            },
            read_id: self.read_id.to_string(),
            request_hash: fingerprint(
                serde_json::to_vec(&(self.tool, &self.args)).expect("serializable read"),
            ),
        }
    }
}

pub async fn serve() -> anyhow::Result<()> {
    let tls = Tls::load()?;
    let db = crate::pool("AGENT_DATABASE_URL", 12).await?;
    let restored = crate::deletion::check_startup(&db).await?;
    let configuration = crate::configuration::Feed::load()?;
    let models = Models::load(None)?;
    models.restore_catalog(&configuration, &db).await?;
    let state = Worker {
        db,
        models: models.clone(),
        context_cache: crate::context_cache::ContextCache::load(restored)?,
        policy: Policy::new()?,
        reads: Arc::new(Semaphore::new(8)),
        vault: https(&setting("AGENT_VAULT_URL")?)?,
        tools: WorkerTools {
            client: tls.http()?,
            gateway: https(&setting("AGENT_GATEWAY_URL")?)?,
            delegation: DelegationClient::worker(tls.account()?),
        },
    };
    let router = Router::new()
        .route("/internal/evidence", post(review))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .with_state(state.clone());
    let listener = tls.bind(&setting("AGENT_INTERNAL_BIND")?).await?;
    let probes = Router::new()
        .route("/readyz", axum::routing::get(ready))
        .with_state(state.clone());
    let wake = Notify::new();
    let pools = [("worker", &state.db)];
    tokio::select! {
        result = listener.serve("agent-api", router) => result,
        result = crate::transport::serve_probes(probes) => result,
        result = state.work(&wake) => Ok(result?),
        _ = crate::queue::listen(&wake) => Ok(()),
        _ = crate::queue::publish_signals() => Ok(()),
        _ = models.probe() => Ok(()),
        _ = configuration.subscribe() => Ok(()),
        _ = models.watch(&configuration) => Ok(()),
        _ = models.watch_catalog(&configuration, &state.db) => Ok(()),
        _ = crate::quotas::watch(&configuration, &state.db) => Ok(()),
        _ = crate::calendars::watch(&configuration, &state.db) => Ok(()),
        _ = crate::capacity::observe(&pools, None) => Ok(()),
    }
}

async fn ready(State(worker): State<Worker>) -> (axum::http::StatusCode, Json<Value>) {
    if worker.policy.revision().is_err() {
        return crate::transport::readiness(false);
    }
    let check = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("select 1 from agent_run limit 1").execute(&worker.db),
    );
    crate::transport::readiness(check.await.is_ok_and(|result| result.is_ok()))
}

#[cfg(unix)]
async fn termination() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = term.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => result,
    }
}

#[cfg(not(unix))]
async fn termination() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

async fn review(
    State(state): State<Worker>,
    Json(read): Json<Review>,
) -> Result<Json<Value>, Error> {
    let _permit = state.reads.try_acquire().map_err(|_| Error::Busy)?;
    if read.credential.expiry <= Utc::now().timestamp() {
        return Err(Error::Unauthorized);
    }
    read.tool.validate(&read.args)?;
    let operation = read.operation();
    let data = state
        .tools
        .call(&read.credential, &operation, read.tool, &read.args)
        .await?;
    Ok(Json(data))
}

pub(crate) async fn run_with_lease(db: &PgPool, run: &Run, work: impl Future<Output = ()>) {
    let Some(remaining) = Deadline(run.deadline).remaining() else {
        return;
    };
    let renew = async {
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + LEASE_HEARTBEAT,
            LEASE_HEARTBEAT,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            heartbeat.tick().await;
            if db::renew(db, run).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = work => {},
        () = renew => {},
        () = tokio::time::sleep(remaining) => {},
    }
}

impl Worker {
    async fn work(&self, wake: &Notify) -> std::io::Result<()> {
        let mut jobs = JoinSet::new();
        let mut tick = tokio::time::interval(crate::queue::scan_interval());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let stop = termination();
        tokio::pin!(stop);
        'claiming: loop {
            tokio::select! {
                biased;
                result = &mut stop => { result?; break; }
                _ = jobs.join_next(), if !jobs.is_empty() => {}
                _ = tick.tick() => {}
                _ = wake.notified() => {
                    let jitter = Uuid::new_v4().as_bytes()[0] % 25;
                    tokio::time::sleep(Duration::from_millis(u64::from(jitter))).await;
                }
            }
            while jobs.len() < self.models.max_concurrent_runs() {
                tokio::select! {
                    biased;
                    result = &mut stop => { result?; break 'claiming; }
                    _ = std::future::ready(()) => {}
                }
                let route = self.models.snapshot();
                match db::claim_with_route(&self.db, &route).await {
                    Ok(Some((run, claim))) => {
                        let worker = self.clone();
                        jobs.spawn(async move {
                            worker.execute(run, claim).await;
                        });
                    }
                    Ok(None) => break,
                    Err(_) => {
                        tracing::warn!("agent queue temporarily unavailable");
                        break;
                    }
                }
            }
        }
        tracing::info!(active = jobs.len(), "agent Worker draining");
        if tokio::time::timeout(DRAIN_LIMIT, async {
            while jobs.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            tracing::warn!(
                remaining = jobs.len(),
                "agent Worker drain deadline reached"
            );
            jobs.abort_all();
        }
        Ok(())
    }

    async fn execute(&self, run: Run, claim: Uuid) {
        run_with_lease(&self.db, &run, async {
            if let Err(error) = self.drive(&run, claim).await
                && !matches!(error, Error::LostLease)
            {
                let code = error.run_code();
                if let Err(error) =
                    db::finish(&self.db, &run, "failed", None, Some(code), &[]).await
                    && !matches!(error, Error::LostLease)
                {
                    tracing::warn!(run_id=%run.id, "failed to persist run result");
                }
            }
        })
        .await;
    }

    async fn credential(&self, run: &Run, claim: Uuid) -> Result<Credential, Error> {
        let response = self
            .tools
            .client
            .post(self.vault.clone())
            .json(&Claim {
                run: run.id,
                epoch: run.lease_epoch,
                claim,
            })
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        match response.status().as_u16() {
            200 => response.json().await.map_err(|_| Error::Unavailable),
            401 | 403 => Err(Error::Unauthorized),
            409 => Err(Error::LostLease),
            _ => Err(Error::Unavailable),
        }
    }

    async fn drive(&self, run: &Run, claim: Uuid) -> Result<(), Error> {
        loop {
            match self.content(run, "worker_start") {
                Err(Error::PolicyUnavailable)
                    if Deadline(run.deadline)
                        .remaining()
                        .is_some_and(|left| left > Duration::from_secs(1)) =>
                {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                result => {
                    result?.value(&run.input.0)?;
                    break;
                }
            }
        }
        let credential = self.credential(run, claim).await?;
        let receipt_posting = business::is_receipt_posting_request(&run.input.text);
        if run.contract_version >= db::PURCHASE_PAYMENT_ENTRY_CONTRACT
            && (receipt_posting
                || run.input.resume_from_run_id.is_none()
                    && business::is_purchase_payment_request(&run.input.text))
        {
            let order = run
                .input
                .context
                .reference
                .as_ref()
                .filter(|reference| {
                    reference.kind == business::ReferenceKind::PurchaseOrder
                        && !reference.id.is_nil()
                })
                .map(|reference| reference.id);
            let answer = if receipt_posting {
                Answer::receipt_posting()
            } else {
                Answer::purchase_payment(order)
            };
            let content = self.content(run, "delivery")?;
            content.value(&run.input.0)?;
            content.value(&answer)?;
            let status = if answer.action.is_some() {
                "completed"
            } else {
                "clarification"
            };
            if run.contract_version >= db::TASK_VERSION_CONTRACT && run.plan.is_none() {
                let mut plan = Plan::empty(None, run.input.context.clone());
                plan.bind_task(run.id, None);
                db::save_plan(&self.db, run, &plan).await?;
            }
            return db::finish(&self.db, run, status, Some(&answer), None, &[]).await;
        }
        let op = AdmissionOperation {
            purpose: "run".into(),
            run_id: run.id.to_string(),
            request_hash: URL_SAFE_NO_PAD.encode(&run.request_hash),
            read_id: String::new(),
            evidence_id: String::new(),
        };
        let mut plan = if let Some(saved) = &run.plan {
            saved.0.clone()
        } else {
            let (mut plan, revision) = self.plan(run, &credential, &op).await?;
            if run.contract_version >= db::TASK_VERSION_CONTRACT && plan.task_id.is_none() {
                plan.bind_task(run.id, None);
            }
            if let Some(revision) = revision {
                self.save_bound_plan(run, &plan, revision).await?;
            } else {
                db::save_plan(&self.db, run, &plan).await?;
            }
            plan
        };
        if plan.clarification.is_some() {
            return self.finish_clarification(run, claim, &plan).await;
        }
        if let Some(pair) = plan.catalogue_pair.take() {
            if let Some(answer) = self
                .resolve_catalogue_pair(run, &credential, &op, &mut plan, pair)
                .await?
            {
                return self
                    .finish_catalogue_clarification(run, claim, answer)
                    .await;
            }
        } else if let Some(lookup) = plan.lookup.clone() {
            let port = CatalogueTools {
                worker: self,
                run,
                credential: &credential,
                op: &op,
            };
            let result = psi_agent_framework::drive(tool_ledger::LOOKUP, &[lookup], &port)
                .await?
                .pop()
                .ok_or(Error::Unavailable)??;
            let content = self.content(run, "catalogue")?;
            if let Some(candidate) =
                result.confirmed(plan.catalogue_confirmation.as_ref(), &content)?
            {
                plan.apply_catalogue_choice(&run.input.0, candidate.context);
                db::save_plan(&self.db, run, &plan).await?;
            } else {
                if matches!(
                    plan.catalogue_confirmation,
                    Some(CatalogueConfirmation::Selected(_))
                ) {
                    plan.catalogue_confirmation = Some(CatalogueConfirmation::SelectAgain);
                    db::save_plan(&self.db, run, &plan).await?;
                }
                let text = if result.lookup.tool == Tool::PurchaseOrderCandidates {
                    if result.candidates.is_empty() {
                        "当前可见范围内没有匹配的采购单，请核对单号。"
                    } else if plan.catalogue_confirmation.is_some() {
                        "采购单候选已更新，请重新选择或输入准确单号。"
                    } else {
                        "请选择要核对的采购单，也可以输入准确单号。"
                    }
                } else if result.candidates.is_empty() {
                    "当前可见范围内没有匹配记录，请核对名称或编码。"
                } else if plan.catalogue_confirmation.is_some() {
                    "请从当前可用的候选中重新选择。"
                } else {
                    "请选择匹配的查询对象。"
                };
                return self
                    .finish_catalogue_clarification(run, claim, (text, result))
                    .await;
            }
        }
        if plan.clarification.is_some() {
            return self.finish_clarification(run, claim, &plan).await;
        }
        let port = RunTools {
            worker: self,
            run,
            credential: &credential,
            op: &op,
            plan: &plan,
        };
        let mut results = business::execution::Results::new(
            &plan,
            run.contract_version >= db::CHANNEL_PURCHASE_CONTRACT,
        );
        let executed = psi_agent_framework::drive_batches(
            tool_ledger::BUSINESS,
            plan.calls.clone(),
            &port,
            |batch| results.observe(batch, || self.content(run, "tool_result")),
        )
        .await;
        match executed {
            Ok(()) => {}
            Err(BatchError {
                step,
                error: Error::Budget,
            }) if step > tool_ledger::BUSINESS => results.exhausted(),
            Err(error) => return Err(error.error),
        }
        if results.warehouse_scope_unavailable() {
            plan.require_warehouse_choice();
            db::save_plan(&self.db, run, &plan).await?;
            return self.finish_clarification(run, claim, &plan).await;
        }
        let (facts, mut evidence, missing) = results.finish();
        self.credential(run, claim).await?;
        let content = self.content(run, "delivery")?;
        content.value(&run.input.0)?;
        let answer = content.completed(facts, &mut evidence, missing)?;
        db::finish(&self.db, run, "completed", Some(&answer), None, &evidence).await
    }

    async fn catalogue_result(
        &self,
        run: &Run,
        credential: &Credential,
        op: &AdmissionOperation,
        index: usize,
        lookup: Call,
    ) -> Result<CatalogueResult, Error> {
        let at = Position {
            step: tool_ledger::LOOKUP,
            index,
        };
        if !matches!(
            tool_ledger::start(&self.db, run, at, &lookup).await?,
            Start::Send
        ) {
            return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
        }
        let data = self
            .dispatch(run, credential, op, &lookup, Some(at))
            .await?;
        let candidates = business::catalogue_candidates(&lookup, &data)?;
        tool_ledger::record(&self.db, run, at, &lookup, &data, false).await?;
        let exact = if lookup.tool == Tool::PurchaseOrderCandidates {
            (lookup.args["doc_no"].is_string()
                && data["coverage"] == "complete"
                && candidates.len() == 1)
                .then_some(0)
        } else {
            business::unique_catalogue_match(&data)
        };
        Ok(CatalogueResult {
            lookup,
            read_at: business::timestamp(&data["read_at"]).ok_or(Error::Unavailable)?,
            exact,
            candidates,
        })
    }

    async fn resolve_catalogue_pair(
        &self,
        run: &Run,
        credential: &Credential,
        op: &AdmissionOperation,
        plan: &mut Plan,
        mut pair: CataloguePair,
    ) -> Result<Option<(&'static str, CatalogueResult)>, Error> {
        let calls = [pair.warehouse.call.clone(), pair.product.call.clone()];
        let port = CatalogueTools {
            worker: self,
            run,
            credential,
            op,
        };
        let mut results = psi_agent_framework::drive(tool_ledger::LOOKUP, &calls, &port)
            .await?
            .into_iter();
        let warehouses = results.next().ok_or(Error::Unavailable)??;
        let products = results.next().ok_or(Error::Unavailable)??;
        let content = self.content(run, "catalogue")?;
        let warehouse = warehouses.confirmed(pair.warehouse.confirmation.as_ref(), &content)?;
        let product = products.confirmed(pair.product.confirmation.as_ref(), &content)?;
        let answer = match (warehouse, product) {
            (Some(warehouse), Some(product)) => {
                plan.apply_catalogue_pair(warehouse, product);
                None
            }
            (warehouse, product) => {
                let (kind, result, prompt, missing) = if warehouse.is_none() {
                    (
                        CatalogueKind::Warehouse,
                        warehouses,
                        "请选择要查询的仓库。",
                        "当前可见范围内没有匹配的仓库，请核对名称或编码。",
                    )
                } else {
                    (
                        CatalogueKind::Product,
                        products,
                        "请选择要查询的商品规格。",
                        "当前可见范围内没有匹配的商品，请核对名称或编码。",
                    )
                };
                pair.asking = Some(kind);
                pair.warehouse.confirmation = Some(warehouse.map_or(
                    CatalogueConfirmation::SelectAgain,
                    CatalogueConfirmation::Selected,
                ));
                pair.product.confirmation = Some(product.map_or(
                    CatalogueConfirmation::SelectAgain,
                    CatalogueConfirmation::Selected,
                ));
                plan.catalogue_pair = Some(pair);
                Some((
                    if result.candidates.is_empty() {
                        missing
                    } else {
                        prompt
                    },
                    result,
                ))
            }
        };
        db::save_plan(&self.db, run, plan).await?;
        Ok(answer)
    }

    async fn finish_catalogue_clarification(
        &self,
        run: &Run,
        claim: Uuid,
        (text, result): (&str, CatalogueResult),
    ) -> Result<(), Error> {
        let mut answer = Answer::clarification(text.into());
        answer.candidates = result.candidates;
        let descriptor = Evidence {
            id: Uuid::now_v7(),
            call: result.lookup,
            read_at: result.read_at,
            source_watermark: None,
            snapshot: None,
            window: None,
            cutoff: None,
            period_role: None,
            warehouses: vec![],
            warehouse_scope: None,
            warehouse_labels: Vec::new(),
            consistency: None,
            has_more_finance_rows: None,
            target: None,
        };
        self.credential(run, claim).await?;
        let content = self.content(run, "delivery")?;
        content.value(&run.input.0)?;
        let answer = content.clarification(answer)?;
        let descriptors = if answer.candidates.is_empty() {
            vec![]
        } else {
            vec![descriptor]
        };
        db::finish(
            &self.db,
            run,
            "clarification",
            Some(&answer),
            None,
            &descriptors,
        )
        .await
    }

    async fn finish_clarification(&self, run: &Run, claim: Uuid, plan: &Plan) -> Result<(), Error> {
        let mut answer =
            Answer::clarification(plan.clarification.clone().ok_or(Error::Unavailable)?);
        answer.time_choices = plan.time_choices();
        answer.history_choices = plan
            .history_offers
            .iter()
            .map(|offer| offer.choice.clone())
            .collect();
        if plan.awaiting_inventory_metric {
            answer.metric_choices = ["期末库存", "净报损", "库存和报损"]
                .map(str::to_owned)
                .to_vec();
            answer.metric_window = plan.window.clone();
        }
        answer.choose_warehouse = plan.choose_warehouse;
        self.credential(run, claim).await?;
        let content = self.content(run, "delivery")?;
        content.value(&run.input.0)?;
        let answer = content.clarification(answer)?;
        db::finish(&self.db, run, "clarification", Some(&answer), None, &[]).await
    }

    async fn result(
        &self,
        run: &Run,
        credential: &Credential,
        op: &AdmissionOperation,
        at: Position,
        call: &Call,
        plan: &Plan,
    ) -> Result<ToolReceipt, Error> {
        let (data, sent) = match tool_ledger::start(&self.db, run, at, call).await? {
            Start::Send => (
                self.dispatch(run, credential, op, call, Some(at)).await?,
                true,
            ),
            Start::ResumePage(checkpoint) => {
                let mut data = self.dispatch(run, credential, op, call, Some(at)).await?;
                checkpoint.reuse_cursor(&mut data)?;
                (data, true)
            }
            Start::Receipt(saved) => (
                self.validate_snapshot(run, credential, op, call, plan, saved)
                    .await?,
                false,
            ),
        };
        let (window, role) = plan.period(call);
        let mut rendered = if let Some(LossDetails::Read(report)) = &plan.loss_details {
            if report.call.tool != call.tool || report.call.args != call.args {
                return Err(Error::Conflict("TOOL_PLAN_CHANGED"));
            }
            report.check_loss_detail(&data, run.org_id)?
        } else {
            business::check_planned_result(
                call,
                &data,
                window,
                run.org_id,
                plan.intent,
                plan.analysis.as_ref(),
            )?
        };
        if let Some(role) = role {
            rendered.0.period_role = Some(role);
            for fact in &mut rendered.1 {
                fact.label = format!("{} · {}", role.label(), fact.label);
            }
        }
        let snapshot_allowed = !self.content(run, "tool_receipt")?.masked_value(&data)?;
        if sent {
            tool_ledger::record(&self.db, run, at, call, &data, snapshot_allowed).await?;
        }
        Ok((data, rendered))
    }

    async fn validate_snapshot(
        &self,
        run: &Run,
        credential: &Credential,
        op: &AdmissionOperation,
        call: &Call,
        plan: &Plan,
        mut data: Value,
    ) -> Result<Value, Error> {
        let (evidence, _, _) = business::check_planned_result(
            call,
            &data,
            plan.period(call).0,
            run.org_id,
            plan.intent,
            plan.analysis.as_ref(),
        )?;
        let page = Call {
            tool: Tool::InventoryEvidencePage,
            args: json!({"evidence_ref":evidence.snapshot,"limit":1}),
        };
        let current = self.dispatch(run, credential, op, &page, None).await?;
        if !business::inventory_matches(
            &current,
            evidence.window.as_ref().unwrap(),
            evidence.snapshot.unwrap(),
            &evidence.warehouses,
        ) || current["scope"]["group_by"] != data["scope"]["group_by"]
            || business::timestamp(&current["read_at"]) != Some(evidence.read_at)
            || current["source_watermark"] != data["source_watermark"]
        {
            return Err(Error::Hidden);
        }
        if current["cost_visible"] != true && data["cost_visible"] == true {
            data["cost_visible"] = json!(false);
            for row in data["rows"].as_array_mut().into_iter().flatten() {
                if let Some(item) = row.as_object_mut() {
                    item.retain(|key, _| !key.ends_with("_value_minor"));
                }
            }
        }
        Ok(data)
    }

    async fn dispatch(
        &self,
        run: &Run,
        credential: &Credential,
        op: &AdmissionOperation,
        call: &Call,
        position: Option<Position>,
    ) -> Result<Value, Error> {
        let authorize_send = |retry| async move {
            let content = self.content(run, "tool_send")?;
            content.value(&run.input.0)?;
            content.value(&call.args)?;
            match position {
                Some(at) => tool_ledger::send(&self.db, run, at, call, retry).await,
                None => tool_ledger::extra(&self.db, run, call).await,
            }
        };
        let response = Deadline(run.deadline)
            .within(Duration::from_secs(12), async {
                if run.contract_version < db::TOOL_SEND_CONTRACT {
                    authorize_send(false).await?;
                    return self.tools.call(credential, op, call.tool, &call.args).await;
                }
                self.tools
                    .call_budgeted(credential, op, call.tool, &call.args, authorize_send)
                    .await
            })
            .await
            .ok_or(Error::Unavailable)??;
        self.content(run, "tool_receive")?.masked_value(&response)?;
        Ok(response)
    }

    fn content(&self, run: &Run, phase: &'static str) -> Result<PolicyReview, Error> {
        self.policy.review(run.org_id, Some(run.id), phase)
    }

    async fn save_bound_plan(
        &self,
        run: &Run,
        plan: &Plan,
        revision: PlanRevision,
    ) -> Result<(), Error> {
        let mut tx = self.db.begin().await?;
        match db::fence_history(&mut tx, run, revision.history).await {
            Err(Error::Conflict("HISTORY_CHANGED")) => {
                return Err(Error::Conflict(revision.conflict));
            }
            result => result?,
        }
        if self.policy.revision()? != revision.policy {
            return Err(Error::Conflict(revision.conflict));
        }
        db::write_plan(&mut tx, run, plan).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn plan(
        &self,
        run: &Run,
        credential: &Credential,
        operation: &AdmissionOperation,
    ) -> Result<(Plan, Option<PlanRevision>), Error> {
        let mut input = run.input.0.clone();
        let task_versions = run.contract_version >= db::TASK_VERSION_CONTRACT;
        if task_versions && let Some(text) = business::new_task_question(&input.text) {
            input.text = text.to_owned();
            input.start_new_task = true;
        }
        if run.contract_version >= db::INVENTORY_FOLLOWUP_CONTRACT {
            input = business::inventory_scope_input(
                &input,
                run.contract_version >= db::INVENTORY_GROUPING_CONTRACT,
            );
        }
        let reply_to = input.reply_to_run_id;
        let selected_result = input.resume_from_run_id;
        let direct_resume = selected_result.is_some()
            && matches!(
                input.text.trim(),
                "沿用这一轮查询" | "按仓库拆开" | "看合计"
            );
        let loss_request = (run.contract_version >= db::LOSS_DETAILS_CONTRACT)
            .then(|| LossDetailRequest::parse(&input.text))
            .flatten();
        let history_contract = run.contract_version.max(db::CLARIFICATION_CONTRACT);
        let supported = &db::SUPPORTED_CONTRACTS
            [..db::SUPPORTED_CONTRACTS.partition_point(|version| *version <= history_contract)];
        let review = self.content(run, "plan_history")?;
        let history = self.history(run, credential, operation, input.start_new_task);
        if run.contract_version >= db::HISTORY_RECALL_CONTRACT
            && !input.start_new_task
            && reply_to.is_none()
            && selected_result.is_none()
            && input.context.reference.is_none()
            && input.context.payment_statement.is_none()
            && let Some(target) = recall::target(&input.text)
        {
            return self
                .recall_plan(&history, input, supported, &review, target)
                .await;
        }
        let interpreting = !input.text.trim().is_empty()
            && !direct_resume
            && reply_to.is_none()
            && loss_request.is_none()
            && self.models.configured(run.org_id);
        let (decision, analysis) = if interpreting {
            let metrics = (run.contract_version >= db::ANALYSIS_CONTRACT)
                .then(|| business::analysis::catalog(&credential.scopes));
            let output = self.models.infer(&self.db, run, &history, metrics).await?;
            (output.intent, output.analysis)
        } else {
            (None, None)
        };
        let assistant = match decision {
            Some(IntentDecision::Assistant(intent)) => Some(intent),
            _ => None,
        };
        match assistant {
            Some(AssistantIntent::AssistantIdentity) => {
                return Ok((Plan::assistant_identity(), None));
            }
            Some(AssistantIntent::AccessScope) => {
                let scope = match self.tools.available_tools(credential, operation).await {
                    Ok(scope) => scope,
                    Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                    Err(_) => AvailableTools {
                        incomplete: true,
                        ..Default::default()
                    },
                };
                return Ok((
                    Plan::available_queries(&scope.tools, scope.inventory_cost, scope.incomplete),
                    None,
                ));
            }
            Some(AssistantIntent::ClarifyScope) => {
                return Ok((
                    Plan::query_guidance(
                        "您想了解当前账号能查看哪些业务，还是想知道这份结果可以按哪些维度查看？",
                    ),
                    None,
                ));
            }
            _ => {}
        }
        if interpreting && decision.is_none() && !business::inventory_topic(&input.text) {
            let plan = if input.context.reference.is_some() {
                Plan::unclear_reference_question()
            } else {
                Plan::query_guidance("请说明您想查看的业务、结果或查询条件。")
            };
            return Ok((plan, None));
        }
        let continue_confirmed = !input.start_new_task
            && (direct_resume || assistant == Some(AssistantIntent::ContinueQuery));
        let dimensions = assistant == Some(AssistantIntent::ResultDimensions);
        let resume_from = selected_result.filter(|_| continue_confirmed);
        input.resume_from_run_id = resume_from;
        let previous = if input.start_new_task {
            None
        } else {
            sqlx::query_as::<_, PreviousTurn>(
                "select r.id,r.status='clarification' as is_clarification,
                 r.received_at,r.turn_seq,r.timezone,r.week_start,r.calendar_revision,
                 r.previous_accounting_period,c.history_revision,
                 case when r.contract_version=any($3) then r.input end as input,
                 case when r.contract_version=any($3) then r.plan end as plan,
                 case when r.contract_version=any($3) and ($8::uuid is not null or $10 or r.status='clarification'
                    and not exists (select 1 from agent_run later where later.conversation_id=r.conversation_id
                    and later.turn_seq>r.turn_seq and later.turn_seq<$2 and later.status in ('completed','clarification')))
                    then r.answer end as answer
                 from agent_run r join agent_conversation c on c.id=r.conversation_id
                 where c.id=$1 and r.turn_seq<$2 and r.status in ('completed','clarification')
                 and ($4 or (r.plan is not null and r.contract_version=any($3)))
                 and ($8::uuid is null or (r.id=$8 and r.status='completed'))
                 and (not $9 or (r.status='completed' and r.plan->>'intent' is not null))
                 and c.org_id=$5 and c.issuer=$6 and c.subject=$7 and c.deleted_at is null
                 order by r.turn_seq desc limit 1",
            )
            .bind(run.conversation_id)
            .bind(run.turn_seq)
            .bind(supported)
            .bind(reply_to.is_some() || loss_request.is_some() || resume_from.is_some())
            .bind(run.org_id)
            .bind(&run.issuer)
            .bind(run.subject)
            .bind(resume_from)
            .bind(continue_confirmed || dimensions)
            .bind(dimensions)
            .fetch_optional(&self.db)
            .await?
        };
        let prior = previous.as_ref().and_then(|turn| {
            let review = review.for_run(turn.id);
            let (input, plan) = (turn.input.as_ref()?, turn.plan.as_ref()?);
            let allowed = if turn.is_clarification && !plan.history_offers.is_empty() {
                // The offered versions are filtered individually against the answer and
                // rechecked on selection. Here validate only the pending query conditions.
                let mut pending = plan.0.clone();
                pending.history_offers.clear();
                review.value(&pending)
            } else {
                review.value(&plan.0)
            };
            (review.value(&input.0).is_ok() && allowed.is_ok()).then_some(&plan.0)
        });
        if dimensions {
            let visible_result = previous.as_ref().is_some_and(|turn| {
                turn.answer.as_ref().is_some_and(|answer| {
                    !answer.evidence.is_empty()
                        && review.for_run(turn.id).masked_text(&answer.text).is_ok()
                })
            });
            let intent = prior
                .filter(|_| visible_result)
                .and_then(|plan| plan.intent);
            return Ok((Plan::result_dimensions(intent), None));
        }
        if continue_confirmed && resume_from.is_none() && prior.is_none() {
            return Ok((
                Plan::query_guidance("请先指定要继续的查询，或说明新的查询条件。"),
                None,
            ));
        }
        if resume_from.is_some()
            && (prior.is_none_or(|plan| {
                !plan.intent.is_some_and(Intent::inventory) || plan.window.is_none()
            }) || previous.as_ref().is_none_or(|turn| {
                let content = review.for_run(turn.id);
                turn.answer.as_ref().is_none_or(|answer| {
                    content.masked_text(&answer.text).is_err()
                        || !answer.evidence.iter().any(|item| {
                            matches!(
                                item["tool"].as_str(),
                                Some(
                                    "inventory_period_summary"
                                        | "inventory_loss_ranking"
                                        | "inventory_evidence_page"
                                )
                            )
                        })
                })
            }))
        {
            return Err(Error::Conflict("HISTORY_REFERENCE_UNAVAILABLE"));
        }
        let open = previous
            .as_ref()
            .filter(|turn| turn.is_clarification)
            .and_then(|turn| {
                let answer = review
                    .for_run(turn.id)
                    .clarification(turn.answer.as_ref()?.0.clone())
                    .ok()?;
                (answer.coverage == "clarification").then_some(Clarification {
                    id: turn.id,
                    anchor: turn,
                    state: (prior?, answer),
                })
            });
        let binding = clarification::bind(reply_to.as_ref(), open)
            .map_err(|_| Error::Conflict("CLARIFICATION_CHANGED"))?;
        let prior = prior.filter(|_| {
            binding.is_some() || previous.as_ref().is_none_or(|turn| !turn.is_clarification)
        });
        if run.contract_version >= db::HISTORY_RECALL_CONTRACT
            && let Some(bound) = &binding
            && !bound.state.0.history_offers.is_empty()
            && (reply_to.is_some() || recall::choice_turn(&input.text).is_some())
        {
            return self
                .confirm_history(&history, input, supported, &review, bound)
                .await;
        }
        if run.contract_version >= db::HISTORY_RECALL_CONTRACT
            && resume_from.is_none()
            && reply_to.is_none()
            && recall::choice_turn(&input.text).is_some()
        {
            return Err(Error::Conflict("CLARIFICATION_CHANGED"));
        }
        if let Some(request) = loss_request {
            let source = previous.as_ref().zip(prior).and_then(|(turn, plan)| {
                if let Some(LossDetails::Choose { source, .. }) = &plan.loss_details {
                    binding.as_ref().map(|_| *source)
                } else if !turn.is_clarification {
                    Some(turn.id)
                } else {
                    None
                }
            });
            let mut reports = if let Some(source) = source {
                self.loss_reports(run, source, supported, &review).await?
            } else {
                vec![]
            };
            if let Some(bound) = &binding
                && let Some(LossDetails::Choose { choices, .. }) = &bound.state.0.loss_details
            {
                reports.retain(|item| {
                    choices.iter().any(|period| {
                        Some(period.snapshot) == item.snapshot
                            && Some(period.role) == item.period_role
                            && Some(&period.choice.window) == item.window.as_ref()
                            && bound.state.1.time_choices.contains(&period.choice)
                    })
                });
                if matches!(request, LossDetailRequest::Period(_))
                    && !reports.iter().any(|item| request.includes(item))
                {
                    return Err(Error::Conflict("CLARIFICATION_CHANGED"));
                }
            }
            let revision = previous.as_ref().map(|turn| PlanRevision {
                history: turn.history_revision,
                policy: review.version(),
                conflict: if reply_to.is_some() {
                    "CLARIFICATION_CHANGED"
                } else {
                    "HISTORY_CHANGED"
                },
            });
            let filters = prior.map(|plan| plan.filters.clone()).unwrap_or_default();
            let mut plan = Plan::loss_details(&input, request, source, filters, reports);
            plan.based_on_run_id = resume_from;
            if task_versions && source.is_some() {
                plan.bind_task(
                    run.id,
                    previous
                        .as_ref()
                        .zip(prior)
                        .map(|(turn, plan)| (turn.id, plan)),
                );
            }
            return Ok((plan, revision));
        }
        let mut reply_anchor = None;
        let mut revision = resume_from
            .zip(previous.as_ref())
            .map(|(_, base)| PlanRevision {
                history: base.history_revision,
                policy: review.version(),
                conflict: "HISTORY_CHANGED",
            });
        if let Some(bound) = binding {
            let (prior, answer) = bound.state;
            let expected = || PlanRevision {
                history: bound.anchor.history_revision,
                policy: review.version(),
                conflict: "CLARIFICATION_CHANGED",
            };
            if run.contract_version >= db::CLARIFICATION_CONTRACT
                && let Some(mut resumed) = prior.resume_catalogue(&input, &answer.candidates)
            {
                if task_versions {
                    resumed.bind_task(run.id, Some((bound.id, prior)));
                }
                return Ok((resumed, Some(expected())));
            }
            if prior.answers_clarification(&input, &answer) {
                reply_anchor = Some(bound.anchor);
            }
            if reply_anchor.is_some() || reply_to.is_some() {
                revision = Some(expected());
            }
        }
        let preferred: Option<Value> = sqlx::query_scalar(
            "select value from agent_memory where org_id=$1 and issuer=$2
            and subject=$3 and client_id=$4 and key='default_warehouse' and value is not null",
        )
        .bind(run.org_id)
        .bind(&run.issuer)
        .bind(run.subject)
        .bind(credential.client.as_deref())
        .fetch_optional(&self.db)
        .await?;
        let warehouse = preferred
            .filter(|value| review.value(value).is_ok())
            .and_then(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()));
        let inferred = match decision {
            Some(IntentDecision::Business(intent)) => Some(intent),
            _ => None,
        };
        if !interpreting
            && !continue_confirmed
            && reply_anchor.is_none()
            && reply_to.is_none()
            && input.context.reference.is_some()
            && business::classify(&input.text).is_none()
        {
            return Ok((Plan::unclear_reference_question(), revision));
        }
        let calendar = if let Some(origin) = reply_anchor {
            calendar(
                origin.received_at,
                &origin.timezone,
                origin.week_start,
                origin.turn_seq,
                origin.calendar_revision,
                origin.previous_accounting_period.as_ref(),
            )?
        } else {
            calendar(
                run.received_at,
                &run.timezone,
                run.week_start,
                run.turn_seq,
                run.calendar_revision,
                run.previous_accounting_period.as_ref(),
            )?
        };
        let prior = prior.filter(|_| continue_confirmed || reply_anchor.is_some());
        let mut plan = business::plan_query(
            &input,
            prior,
            inferred,
            calendar,
            warehouse,
            continue_confirmed,
        );
        if run.contract_version >= db::OUTSTANDING_ITEMS_CONTRACT {
            plan.filter_outstanding(&input.text, prior);
        }
        if run.contract_version >= db::ANALYSIS_CONTRACT {
            business::analysis::apply(&mut plan, analysis.as_ref(), prior, &credential.scopes);
        }
        plan.based_on_run_id = resume_from;
        if task_versions
            && (plan.uses_previous || resume_from.is_some())
            && let Some((base, matched)) = previous.as_ref().zip(prior)
        {
            plan.bind_task(run.id, Some((base.id, matched)));
            revision.get_or_insert(PlanRevision {
                history: base.history_revision,
                policy: review.version(),
                conflict: "HISTORY_CHANGED",
            });
        }
        if run.contract_version >= db::PURCHASE_CANDIDATES_CONTRACT
            && resume_from.is_none()
            && !input.context.clears_scope()
        {
            plan.offer_purchase_candidates(&input, calendar);
        }
        if plan.catalogue_pair.is_some()
            && (run.contract_version < db::PAIRED_CATALOGUE_CONTRACT
                || plan.awaiting_inventory_metric
                    && run.contract_version < db::METRIC_SCOPE_CONTRACT)
        {
            plan.require_single_named_filter();
        }
        Ok((plan, revision))
    }

    fn history<'a>(
        &'a self,
        run: &'a Run,
        credential: &'a Credential,
        operation: &'a AdmissionOperation,
        starts_task: bool,
    ) -> History<'a> {
        History {
            db: &self.db,
            cache: &self.context_cache,
            run,
            policy: &self.policy,
            tools: &self.tools,
            credential,
            operation,
            starts_task,
        }
    }

    async fn recall_plan(
        &self,
        history: &History<'_>,
        input: Input,
        supported: &[i16],
        review: &PolicyReview,
        target: RecallTarget,
    ) -> Result<(Plan, Option<PlanRevision>), Error> {
        let run = history.run;
        let revision = PlanRevision {
            history: history.source_revision().await?,
            policy: review.version(),
            conflict: "HISTORY_CHANGED",
        };
        let search = matches!(&target, RecallTarget::Recent(_));
        let mut sources = recall::sources(&self.db, run, supported, target).await?;
        if sources
            .iter()
            .any(|source| source.history_revision != revision.history)
        {
            return Err(Error::Conflict(revision.conflict));
        }
        if !search {
            let source = sources
                .pop()
                .filter(|item| item.offer(review).is_some())
                .ok_or(Error::Conflict("HISTORY_REFERENCE_UNAVAILABLE"))?;
            return Ok((
                Self::resume_inventory(run, input, source, &history.credential.scopes)?,
                Some(revision),
            ));
        }

        let mut complete = sources.len() <= recall::SEARCH_LIMIT;
        let mut visible = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for source in sources.into_iter().take(recall::SEARCH_LIMIT) {
            let Some((offer, evidence)) = source.offer(review) else {
                continue;
            };
            let key = source.key();
            if seen.contains(&key) {
                continue;
            }
            match history.recall_visibility(source.id, &evidence).await? {
                Visibility::Allowed { .. } => {
                    seen.insert(key.clone());
                    visible.push((source, offer, key));
                    if visible.len() == recall::CHOICE_LIMIT {
                        break;
                    }
                }
                Visibility::Hidden => {}
                Visibility::Unavailable => complete = false,
            }
        }
        let plan = match version_recall::resolve(
            visible,
            |(_, _, key)| key.clone(),
            recall::CHOICE_LIMIT,
            complete,
        ) {
            version_recall::Recall::Selected((source, _, _)) => {
                Self::resume_inventory(run, input, source, &history.credential.scopes)?
            }
            version_recall::Recall::Clarify(options) => Plan::history_clarification(
                input.context,
                options.into_iter().map(|(_, offer, _)| offer).collect(),
            ),
            version_recall::Recall::Missing => Plan::history_clarification(input.context, vec![]),
        };
        Ok((plan, Some(revision)))
    }

    async fn confirm_history(
        &self,
        history: &History<'_>,
        mut input: Input,
        supported: &[i16],
        review: &PolicyReview,
        bound: &Clarification<Uuid, &PreviousTurn, (&Plan, Answer)>,
    ) -> Result<(Plan, Option<PlanRevision>), Error> {
        let changed = || Error::Conflict("CLARIFICATION_CHANGED");
        if input.context.reference.is_some() || input.context.payment_statement.is_some() {
            return Err(changed());
        }
        let turn = recall::choice_turn(&input.text).ok_or_else(changed)?;
        let (pending, answer) = &bound.state;
        let expected = pending
            .history_offers
            .iter()
            .find(|offer| {
                offer.choice.turn_seq == turn && answer.history_choices.contains(&offer.choice)
            })
            .ok_or_else(changed)?;
        let mut sources = recall::sources(
            &self.db,
            history.run,
            supported,
            RecallTarget::Run(expected.choice.run_id),
        )
        .await?;
        let source = sources
            .pop()
            .filter(|source| source.history_revision == bound.anchor.history_revision)
            .ok_or_else(changed)?;
        let (offered, evidence) = source.offer(review).ok_or_else(changed)?;
        if &offered != expected
            || !matches!(
                history.recall_visibility(source.id, &evidence).await?,
                Visibility::Allowed { .. }
            )
        {
            return Err(changed());
        }
        let pending_sources = business::conditions::pending_filter_sources(
            &input.context,
            &pending.filters,
            bound.id,
        );
        input.context.inherit(&pending.filters);
        let revision = PlanRevision {
            history: bound.anchor.history_revision,
            policy: review.version(),
            conflict: "CLARIFICATION_CHANGED",
        };
        let mut plan =
            Self::resume_inventory(history.run, input, source, &history.credential.scopes)?;
        plan.condition_sources.extend(pending_sources);
        Ok((plan, Some(revision)))
    }

    fn resume_inventory(
        run: &Run,
        mut input: Input,
        source: recall::Source,
        scopes: &[String],
    ) -> Result<Plan, Error> {
        input.text = "沿用这一轮查询".into();
        input.reply_to_run_id = None;
        input.resume_from_run_id = Some(source.id);
        let calendar = calendar(
            run.received_at,
            &run.timezone,
            run.week_start,
            run.turn_seq,
            run.calendar_revision,
            run.previous_accounting_period.as_ref(),
        )?;
        let mut plan = business::plan(&input, Some(&source.plan.0), None, calendar, None);
        if run.contract_version >= db::ANALYSIS_CONTRACT {
            business::analysis::apply(&mut plan, None, Some(&source.plan.0), scopes);
        }
        if run.contract_version >= db::TASK_VERSION_CONTRACT {
            plan.bind_task(run.id, Some((source.id, &source.plan.0)));
        } else {
            plan.based_on_run_id = Some(source.id);
        }
        Ok(plan)
    }

    async fn loss_reports(
        &self,
        run: &Run,
        source: Uuid,
        supported: &[i16],
        review: &PolicyReview,
    ) -> Result<Vec<Evidence>, Error> {
        let row: Option<(DbJson<Input>, DbJson<Answer>, DbJson<Vec<Evidence>>)> = sqlx::query_as(
            "select r.input,r.answer,coalesce((select jsonb_agg(e.descriptor order by e.id)
             from agent_evidence e where e.run_id=r.id),'[]')
             from agent_run r join agent_conversation c on c.id=r.conversation_id
             where r.id=$1 and c.id=$2 and c.org_id=$3 and c.issuer=$4 and c.subject=$5
             and c.deleted_at is null and r.turn_seq<$6 and r.status='completed'
             and r.answer is not null and r.contract_version=any($7)",
        )
        .bind(source)
        .bind(run.conversation_id)
        .bind(run.org_id)
        .bind(&run.issuer)
        .bind(run.subject)
        .bind(run.turn_seq)
        .bind(supported)
        .fetch_optional(&self.db)
        .await?;
        let Some((input, answer, entries)) = row else {
            return Ok(vec![]);
        };
        let content = review.for_run(source);
        if content.value(&input.0).is_err() || content.masked_text(&answer.text).is_err() {
            return Ok(vec![]);
        }
        let mut reports = Vec::new();
        for item in entries.0 {
            if item.snapshot.is_some()
                && item.window.is_some()
                && matches!(
                    item.call.tool,
                    Tool::InventoryPeriodSummary
                        | Tool::InventoryLossRanking
                        | Tool::InventoryEvidencePage
                )
                && answer
                    .evidence
                    .iter()
                    .any(|public| public["evidence_id"] == json!(item.id))
                && !content.evidence_masked(&item)?
            {
                reports.push(item);
            }
        }
        Ok(reports)
    }
}

struct CatalogueResult {
    lookup: Call,
    read_at: DateTime<Utc>,
    exact: Option<usize>,
    candidates: Vec<Candidate>,
}

impl CatalogueResult {
    fn confirmed(
        &self,
        confirmation: Option<&CatalogueConfirmation>,
        content: &PolicyReview,
    ) -> Result<Option<Candidate>, Error> {
        let selected = match confirmation {
            Some(CatalogueConfirmation::Selected(expected)) => self
                .candidates
                .iter()
                .find(|item| expected.matches_current(item)),
            Some(CatalogueConfirmation::SelectAgain) => None,
            None => self.exact.and_then(|index| self.candidates.get(index)),
        };
        if let Some(candidate) = selected
            && !content.masked(candidate)?
        {
            return Ok(Some(candidate.clone()));
        }
        Ok(None)
    }
}

struct RunTools<'a> {
    worker: &'a Worker,
    run: &'a Run,
    credential: &'a Credential,
    op: &'a AdmissionOperation,
    plan: &'a Plan,
}

struct CatalogueTools<'a> {
    worker: &'a Worker,
    run: &'a Run,
    credential: &'a Credential,
    op: &'a AdmissionOperation,
}

impl ToolPort<Call> for CatalogueTools<'_> {
    type Identity = Vec<u8>;
    type Receipt = CatalogueResult;
    type Error = Error;

    fn identity(&self, call: &Call) -> Self::Identity {
        tool_ledger::identity(call)
    }

    async fn reserve(&self, step: i16, calls: &[Call]) -> Result<(), Error> {
        tool_ledger::reserve_batch(&self.worker.db, self.run, step, calls).await
    }

    async fn execute(&self, position: Position, call: &Call) -> Result<Self::Receipt, Error> {
        self.worker
            .catalogue_result(
                self.run,
                self.credential,
                self.op,
                position.index,
                call.clone(),
            )
            .await
    }

    fn aborts(&self, _: &Error) -> bool {
        true
    }
}

impl ToolPort<Call> for RunTools<'_> {
    type Identity = Vec<u8>;
    type Receipt = ToolReceipt;
    type Error = Error;

    fn identity(&self, call: &Call) -> Self::Identity {
        tool_ledger::identity(call)
    }

    async fn reserve(&self, step: i16, calls: &[Call]) -> Result<(), Error> {
        tool_ledger::reserve_batch(&self.worker.db, self.run, step, calls).await
    }

    async fn execute(&self, position: Position, call: &Call) -> Result<Self::Receipt, Error> {
        self.worker
            .result(
                self.run,
                self.credential,
                self.op,
                position,
                call,
                self.plan,
            )
            .await
    }

    fn aborts(&self, error: &Error) -> bool {
        matches!(
            error,
            Error::LostLease
                | Error::Unauthorized
                | Error::Blocked
                | Error::PolicyUnavailable
                | Error::Conflict("TOOL_PLAN_CHANGED")
        )
    }
}

fn calendar(
    received_at: DateTime<Utc>,
    timezone: &str,
    week_start: i16,
    turn: i64,
    revision: i64,
    previous_accounting_period: Option<&DbJson<AccountingPeriod>>,
) -> Result<business::Calendar, Error> {
    let week = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ]
    .get(week_start as usize)
    .copied()
    .ok_or(Error::Unavailable)?;
    Ok(business::Calendar {
        received_at,
        timezone: timezone.parse().map_err(|_| Error::Unavailable)?,
        week,
        turn,
        revision,
        previous_accounting_period: previous_accounting_period.map(|period| period.0),
    })
}
