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
    history::History,
    lifecycle::{DRAIN_LIMIT, termination, unexpected},
    model::{
        AccountField, AssistantIntent, ContinuationContext, IntentDecision, IntentOutput, Models,
    },
    policy::{AnswerSource, Policy, Review as PolicyReview},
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
    BatchOutcome, Deadline, DriveOptions, ToolPort,
    clarification::{self, Clarification},
    recall as version_recall,
    run::RunPort,
    time::AccountingPeriod,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json as DbJson};
use std::{future::Future, ops::ControlFlow, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore},
    task::JoinSet,
};
use uuid::Uuid;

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

struct Delivery<'a> {
    worker: &'a Worker,
    run: &'a Run,
    review: PolicyReview,
    credential: Credential,
}

impl Delivery<'_> {
    async fn commit(self, answer: &Answer, evidence: &[Evidence]) -> Result<(), Error> {
        let status = if answer.coverage == "clarification" {
            "clarification"
        } else {
            "completed"
        };
        db::finish_checked(
            &self.worker.db,
            self.run,
            status,
            Some(answer),
            None,
            evidence,
            || self.worker.policy.ensure_current(&self.review),
        )
        .await
    }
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

impl PreviousTurn {
    fn visible_plan(&self, review: &PolicyReview) -> Option<&Plan> {
        let review = review.for_run(self.id);
        let (input, plan) = (self.input.as_ref()?, self.plan.as_ref()?);
        review.value(&input.0).ok()?;
        if self.is_clarification && !plan.history_offers.is_empty() {
            // The history offers are reviewed separately upon selection.
            let mut pending = plan.0.clone();
            pending.history_offers.clear();
            review.value(&pending).ok()?;
        } else {
            review.value(&plan.0).ok()?;
        }
        Some(&plan.0)
    }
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
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let mut work = std::pin::pin!(state.work(&wake, stopped));
    let mut evidence = std::pin::pin!(listener.serve("agent-api", router));
    tokio::select! {
        result = &mut evidence => unexpected("evidence listener", result),
        result = crate::transport::serve_probes(probes), if setting("AGENT_PROBE_BIND").is_ok() => unexpected("Worker readiness listener", result),
        () = &mut work => unexpected("Worker claim loop", Ok(())),
        result = crate::queue::listen(&wake), if crate::queue::listens_for_signals() => unexpected("queue listener", result),
        result = crate::queue::publish_signals(), if crate::queue::publishes_signals() => unexpected("queue publisher", result),
        _ = models.probe() => unexpected("model health probes", Ok(())),
        _ = configuration.subscribe(), if configuration.enabled() => unexpected("configuration subscription", Ok(())),
        _ = models.watch(&configuration), if configuration.enabled() => unexpected("model configuration watch", Ok(())),
        _ = models.watch_catalog(&configuration, &state.db), if configuration.model_catalog_source().is_some() => unexpected("model catalogue watch", Ok(())),
        _ = crate::quotas::watch(&configuration, &state.db), if configuration.enabled() => unexpected("quota configuration watch", Ok(())),
        _ = crate::calendars::watch(&configuration, &state.db), if configuration.enabled() => unexpected("calendar configuration watch", Ok(())),
        _ = crate::capacity::observe(&pools, None) => unexpected("Worker capacity sampling", Ok(())),
        signal = termination() => {
            signal?;
            let _ = stop.send(());
            tokio::select! {
                () = &mut work => Ok(()),
                result = &mut evidence => unexpected("evidence listener", result),
            }
        },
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
    // WorkerTools checks the tool scopes before exchange. For proof-bound
    // credentials, the account service also verifies the signed operation.
    let data = state
        .tools
        .call(&read.credential, &operation, read.tool, &read.args)
        .await?;
    Ok(Json(data))
}

pub(crate) enum LeaseOutcome {
    Completed,
    RenewalFailed(Error),
    Deadline,
}

pub(crate) async fn run_with_lease(
    db: &PgPool,
    run: &Run,
    work: impl Future<Output = ()>,
) -> LeaseOutcome {
    let Some(remaining) = Deadline(run.deadline).remaining() else {
        return LeaseOutcome::Deadline;
    };
    let renew = async {
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + LEASE_HEARTBEAT,
            LEASE_HEARTBEAT,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            heartbeat.tick().await;
            if let Err(error) = db::renew(db, run).await {
                return error;
            }
        }
    };
    tokio::select! {
        () = work => LeaseOutcome::Completed,
        error = renew => LeaseOutcome::RenewalFailed(error),
        () = tokio::time::sleep(remaining) => LeaseOutcome::Deadline,
    }
}

impl Worker {
    async fn work(&self, wake: &Notify, mut stop: tokio::sync::oneshot::Receiver<()>) {
        let mut jobs = JoinSet::new();
        let mut tick = tokio::time::interval(crate::queue::scan_interval());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        'claiming: loop {
            tokio::select! {
                biased;
                _ = &mut stop => break,
                result = jobs.join_next(), if !jobs.is_empty() => {
                    if let Some(Err(error)) = result {
                        tracing::error!(%error, "agent execution task stopped unexpectedly");
                    }
                }
                _ = tick.tick() => {}
                _ = wake.notified() => {
                    let jitter = Uuid::new_v4().as_bytes()[0] % 25;
                    tokio::time::sleep(Duration::from_millis(u64::from(jitter))).await;
                }
            }
            let mut retried = false;
            while jobs.len() < self.models.max_concurrent_runs() {
                if !matches!(
                    stop.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ) {
                    break 'claiming;
                }
                let route = self.models.snapshot();
                match db::claim_with_route(&self.db, &route).await {
                    Ok(db::Claim::Acquired(work)) => {
                        retried = false;
                        let (run, claim) = *work;
                        let worker = self.clone();
                        jobs.spawn(async move {
                            worker.execute(run, claim).await;
                        });
                    }
                    Ok(db::Claim::Retry | db::Claim::TenantBusy(_)) if !retried => {
                        retried = true;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Ok(_) => break,
                    Err(error) => {
                        tracing::warn!(code = error.code(), "agent queue temporarily unavailable");
                        break;
                    }
                }
            }
        }
        tracing::info!(active = jobs.len(), "agent Worker draining");
        if tokio::time::timeout(DRAIN_LIMIT, async {
            while let Some(result) = jobs.join_next().await {
                if let Err(error) = result {
                    tracing::error!(%error, "agent execution task stopped during drain");
                }
            }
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
    }

    async fn execute(&self, run: Run, claim: Uuid) {
        let outcome = run_with_lease(&self.db, &run, async {
            if let Err(error) = self.drive(&run, claim).await
                && !matches!(error, Error::LostLease)
            {
                let code = error.run_code();
                for delay in [0, 50, 150] {
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    match db::finish(&self.db, &run, "failed", None, Some(code), &[]).await {
                        Ok(()) | Err(Error::LostLease) => break,
                        Err(error) if matches!(error, Error::Unavailable) && delay < 150 => {}
                        Err(error) => {
                            tracing::warn!(run_id=%run.id, epoch=run.lease_epoch,
                                run_error=code, storage_error=error.code(), "failed to persist run result");
                            break;
                        }
                    }
                }
            }
        })
        .await;
        match outcome {
            LeaseOutcome::Completed => {}
            LeaseOutcome::RenewalFailed(error) => {
                tracing::warn!(run_id=%run.id, epoch=run.lease_epoch, code=error.code(), "agent run lease renewal stopped");
            }
            LeaseOutcome::Deadline => {
                tracing::info!(run_id=%run.id, epoch=run.lease_epoch, "agent run deadline reached");
                if let Err(error) = db::expire_lease(&self.db, &run).await {
                    tracing::warn!(run_id=%run.id, code=error.code(), "agent run deadline will be finalized by a queue scan");
                }
            }
        }
    }

    async fn credential(&self, run: &Run, claim: Uuid) -> Result<Credential, Error> {
        for delay in [100, 250] {
            match self.read_credential(run, claim).await {
                Err(Error::Unavailable) => tokio::time::sleep(Duration::from_millis(delay)).await,
                result => return result,
            }
        }
        self.read_credential(run, claim).await
    }

    async fn read_credential(&self, run: &Run, claim: Uuid) -> Result<Credential, Error> {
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
            let delivery = self.delivery(run, claim).await?;
            delivery.review.value(&answer)?;
            if run.contract_version >= db::TASK_VERSION_CONTRACT && run.plan.is_none() {
                let mut plan = Plan::empty(None, run.input.context.clone());
                plan.bind_task(run.id, None);
                db::save_plan(&self.db, run, &plan).await?;
            }
            return delivery.commit(&answer, &[]).await;
        }
        let credential = self.credential(run, claim).await?;
        let op = AdmissionOperation {
            purpose: "run".into(),
            run_id: run.id.to_string(),
            request_hash: URL_SAFE_NO_PAD.encode(&run.request_hash),
            read_id: String::new(),
            evidence_id: String::new(),
        };
        psi_agent_framework::run::execute(&BusinessRun {
            worker: self,
            run,
            claim,
            credential,
            op,
        })
        .await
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
        self.deliver_clarification(run, claim, answer, Some(descriptor))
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
        self.deliver_clarification(run, claim, answer, None).await
    }

    async fn deliver_clarification(
        &self,
        run: &Run,
        claim: Uuid,
        answer: Answer,
        catalogue: Option<Evidence>,
    ) -> Result<(), Error> {
        let delivery = self.delivery(run, claim).await?;
        let answer = delivery.review.clarification(answer)?;
        let catalogue = catalogue.filter(|_| !answer.candidates.is_empty());
        delivery.commit(&answer, catalogue.as_slice()).await
    }

    async fn delivery<'a>(&'a self, run: &'a Run, claim: Uuid) -> Result<Delivery<'a>, Error> {
        let credential = self.credential(run, claim).await?;
        let review = self.content(run, "delivery")?;
        review.value(&run.input.0)?;
        Ok(Delivery {
            worker: self,
            run,
            review,
            credential,
        })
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
        let implicit_lookup = run.contract_version >= db::ANALYSIS_CONTRACT
            && !input.start_new_task
            && reply_to.is_none()
            && loss_request.is_none()
            && selected_result.is_none()
            && input.context.payment_statement.is_none();
        let last_business = if implicit_lookup {
            self.previous_turn(run, supported, false, None, true, true)
                .await?
        } else {
            None
        };
        let candidate = last_business.as_ref().and_then(|turn| {
            let plan = turn.visible_plan(&review)?;
            (!plan.calls.is_empty()
                && plan
                    .calls
                    .iter()
                    .all(|call| call.tool.delegated_scopes(&credential.scopes).is_some()))
            .then_some((turn, plan))
        });
        let output = if interpreting {
            let metrics = (run.contract_version >= db::ANALYSIS_CONTRACT)
                .then(|| business::analysis::catalog(&credential.scopes));
            let continuation = candidate.map(|(turn, plan)| ContinuationContext {
                summary: plan.continuation_summary(),
                history_revision: turn.history_revision,
                policy_revision: review.version(),
            });
            self.models
                .infer(&self.db, run, &history, metrics, continuation)
                .await?
        } else {
            IntentOutput::default()
        };
        let output = if run.contract_version >= db::ANALYSIS_CONTRACT {
            output.resolve_followup(&input, candidate.map(|(_, plan)| plan))
        } else {
            output
        };
        let decision = output.intent;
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
            Some(AssistantIntent::VerifyPrevious) => {
                let Some(amount) = output
                    .quoted_amount
                    .as_deref()
                    .and_then(|quote| business::normalize_quoted_amount(&input.text, quote))
                    .filter(|_| !input.start_new_task)
                else {
                    return Ok((
                        Plan::query_guidance("你想核对上一轮的哪个金额或哪项结果？"),
                        None,
                    ));
                };
                let revision = PlanRevision {
                    history: history.source_revision().await?,
                    policy: review.version(),
                    conflict: "HISTORY_CHANGED",
                };
                let message = history
                    .review_finance_amount(&amount, revision.history)
                    .await?;
                return Ok((Plan::query_guidance(&message), Some(revision)));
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
        let continue_confirmed =
            !input.start_new_task && (direct_resume || output.is_continuation());
        let dimensions = assistant == Some(AssistantIntent::ResultDimensions);
        let resume_from = selected_result.filter(|_| continue_confirmed);
        input.resume_from_run_id = resume_from;
        let implicit_continuation = implicit_lookup && (continue_confirmed || dimensions);
        let previous = if implicit_continuation {
            candidate.map(|(turn, _)| turn)
        } else {
            None
        };
        let other_previous = if input.start_new_task || implicit_continuation {
            None
        } else {
            self.previous_turn(
                run,
                supported,
                reply_to.is_some() || loss_request.is_some() || resume_from.is_some(),
                resume_from,
                continue_confirmed || dimensions,
                dimensions,
            )
            .await?
        };
        let previous = previous.or(other_previous.as_ref());
        let prior = previous.and_then(|turn| turn.visible_plan(&review));
        if dimensions {
            let visible_result = previous.is_some_and(|turn| {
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
        if implicit_continuation
            && continue_confirmed
            && let Some(turn) = previous
        {
            let visible = if let Some(answer) = turn.answer.as_ref() {
                history.query_scope_visible(turn.id, &answer.0).await?
            } else {
                false
            };
            if !visible {
                return Ok((
                    Plan::query_guidance("上一轮查询的范围当前不可用，请重新指定要查询的条件。"),
                    None,
                ));
            }
        }
        if resume_from.is_some()
            && (prior.is_none_or(|plan| {
                !plan.intent.is_some_and(Intent::inventory) || plan.window.is_none()
            }) || previous.is_none_or(|turn| {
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
        let prior = prior
            .filter(|_| binding.is_some() || previous.is_none_or(|turn| !turn.is_clarification));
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
            let source = previous.zip(prior).and_then(|(turn, plan)| {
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
            let revision = previous.map(|turn| PlanRevision {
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
                    previous.zip(prior).map(|(turn, plan)| (turn.id, plan)),
                );
            }
            return Ok((plan, revision));
        }
        let mut reply_anchor = None;
        let mut revision = resume_from.zip(previous).map(|(_, base)| PlanRevision {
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
        let mut plan = plan_business_query(
            run.contract_version,
            &input,
            prior,
            &output,
            calendar,
            warehouse,
            continue_confirmed,
            &credential.scopes,
        );
        plan.based_on_run_id = resume_from;
        if task_versions
            && (plan.uses_previous || resume_from.is_some())
            && let Some((base, matched)) = previous.zip(prior)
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

    async fn previous_turn(
        &self,
        run: &Run,
        supported: &[i16],
        include_unknown_contract: bool,
        selected: Option<Uuid>,
        business_only: bool,
        include_answer: bool,
    ) -> Result<Option<PreviousTurn>, Error> {
        Ok(sqlx::query_as::<_, PreviousTurn>(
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
              and (not $9 or (r.status='completed' and r.plan->>'intent' is not null
                 and ($8::uuid is not null or not exists (
                     select 1 from agent_run newer
                     where newer.conversation_id=r.conversation_id
                       and newer.turn_seq>r.turn_seq and newer.turn_seq<$2
                       and (newer.input->'start_new_task'='true'::jsonb
                           or newer.input->>'text' ~ '^[[:space:]]*请?[[:space:]]*(另查|(换个问题|另起查询|新问题)($|[[:space:]。，,：:]))')
                 ))))
              and c.org_id=$5 and c.issuer=$6 and c.subject=$7 and c.deleted_at is null
              order by r.turn_seq desc limit 1",
        )
        .bind(run.conversation_id)
        .bind(run.turn_seq)
        .bind(supported)
        .bind(include_unknown_contract)
        .bind(run.org_id)
        .bind(&run.issuer)
        .bind(run.subject)
        .bind(selected)
        .bind(business_only)
        .bind(include_answer)
        .fetch_optional(&self.db)
        .await?)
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

        let matches = version_recall::resolve_checked(
            sources.into_iter(),
            recall::SEARCH_LIMIT,
            recall::CHOICE_LIMIT,
            |source| {
                let (offer, evidence) = source.offer(review)?;
                Some((source.key(), async move {
                    history
                        .recall_visibility(source.id, &evidence)
                        .await
                        .map(|visibility| visibility.map(|()| (source, offer)))
                }))
            },
        )
        .await?;
        let plan = match matches {
            version_recall::Recall::Selected((source, _)) => {
                Self::resume_inventory(run, input, source, &history.credential.scopes)?
            }
            version_recall::Recall::Clarify(options) => Plan::history_clarification(
                input.context,
                options.into_iter().map(|(_, offer)| offer).collect(),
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
                version_recall::Visibility::Visible(())
            )
        {
            return Err(changed());
        }
        let mut pending_sources = input
            .context
            .inherit(Some(&pending.filters), Some(bound.id));
        pending_sources
            .retain(|_, source| matches!(source, business::conditions::Source::Inherited { .. }));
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

struct BusinessRun<'a> {
    worker: &'a Worker,
    run: &'a Run,
    claim: Uuid,
    credential: Credential,
    op: AdmissionOperation,
}

enum RunOutput {
    Clarification(Box<Plan>),
    Catalogue(&'static str, CatalogueResult),
    Answer {
        intent: Option<Intent>,
        source: AnswerSource,
    },
}

impl RunPort for BusinessRun<'_> {
    type Plan = Plan;
    type Output = RunOutput;
    type Error = Error;

    async fn plan(&self) -> Result<Plan, Error> {
        let (worker, run, credential, op) = (self.worker, self.run, &self.credential, &self.op);
        let plan = if let Some(saved) = &run.plan {
            saved.0.clone()
        } else {
            let (mut plan, revision) = worker.plan(run, credential, op).await?;
            if run.contract_version >= db::TASK_VERSION_CONTRACT && plan.task_id.is_none() {
                plan.bind_task(run.id, None);
            }
            if let Some(revision) = revision {
                worker.save_bound_plan(run, &plan, revision).await?;
            } else {
                db::save_plan(&worker.db, run, &plan).await?;
            }
            plan
        };
        Ok(plan)
    }

    async fn resolve(&self, mut plan: Plan) -> Result<ControlFlow<RunOutput, Plan>, Error> {
        let (worker, run, credential, op) = (self.worker, self.run, &self.credential, &self.op);
        if plan.clarification.is_some() {
            return Ok(ControlFlow::Break(RunOutput::Clarification(Box::new(plan))));
        }
        if let Some(pair) = plan.catalogue_pair.take() {
            if let Some(answer) = worker
                .resolve_catalogue_pair(run, credential, op, &mut plan, pair)
                .await?
            {
                return Ok(ControlFlow::Break(RunOutput::Catalogue(answer.0, answer.1)));
            }
        } else if let Some(lookup) = plan.lookup.clone() {
            let port = CatalogueTools {
                worker,
                run,
                credential,
                op,
            };
            let result = psi_agent_framework::drive(tool_ledger::LOOKUP, &[lookup], &port)
                .await?
                .pop()
                .ok_or(Error::Unavailable)??;
            let content = worker.content(run, "catalogue")?;
            if let Some(candidate) =
                result.confirmed(plan.catalogue_confirmation.as_ref(), &content)?
            {
                plan.apply_catalogue_choice(&run.input.0, candidate.context);
                db::save_plan(&worker.db, run, &plan).await?;
            } else {
                if matches!(
                    plan.catalogue_confirmation,
                    Some(CatalogueConfirmation::Selected(_))
                ) {
                    plan.catalogue_confirmation = Some(CatalogueConfirmation::SelectAgain);
                    db::save_plan(&worker.db, run, &plan).await?;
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
                return Ok(ControlFlow::Break(RunOutput::Catalogue(text, result)));
            }
        }
        if plan.clarification.is_some() {
            return Ok(ControlFlow::Break(RunOutput::Clarification(Box::new(plan))));
        }
        Ok(ControlFlow::Continue(plan))
    }

    async fn execute(&self, mut plan: Plan) -> Result<RunOutput, Error> {
        let (worker, run, credential, op) = (self.worker, self.run, &self.credential, &self.op);
        let port = RunTools {
            worker,
            run,
            credential,
            op,
            plan: &plan,
        };
        let mut results = business::execution::Results::new(
            &plan,
            run.contract_version >= db::CHANNEL_PURCHASE_CONTRACT,
        );
        let executed = psi_agent_framework::drive_batches_with_options(
            tool_ledger::BUSINESS,
            plan.calls.clone(),
            &port,
            DriveOptions::default(),
            |batch| results.observe(batch, || worker.content(run, "tool_result")),
        )
        .await;
        match executed.map_err(|failure| failure.error)? {
            BatchOutcome::Completed => {}
            BatchOutcome::Exhausted { .. } => results.exhausted(),
        }
        if results.warehouse_scope_unavailable() {
            plan.require_warehouse_choice();
            db::save_plan(&worker.db, run, &plan).await?;
            return Ok(RunOutput::Clarification(Box::new(plan)));
        }
        let (facts, evidence, missing) = results.finish();
        Ok(RunOutput::Answer {
            intent: plan.intent,
            source: AnswerSource {
                facts,
                evidence,
                missing,
            },
        })
    }

    async fn deliver(&self, output: RunOutput) -> Result<(), Error> {
        let (worker, run, claim, op) = (self.worker, self.run, self.claim, &self.op);
        let (intent, source) = match output {
            RunOutput::Clarification(plan) => {
                return worker.finish_clarification(run, claim, &plan).await;
            }
            RunOutput::Catalogue(text, result) => {
                return worker
                    .finish_catalogue_clarification(run, claim, (text, result))
                    .await;
            }
            RunOutput::Answer { intent, source } => (intent, source),
        };
        let mut delivery = worker.delivery(run, claim).await?;
        let (mut answer, mut evidence) = source.project(&delivery.review)?;
        if (run.contract_version >= db::BUSINESS_EXPLANATION_CONTRACT
            || run.contract_version >= db::RECALL_EXPLANATION_CONTRACT
                && intent == Some(Intent::RecallReason))
            && !answer.facts.is_empty()
            && !answer.has_verified_time_scope()
            && run.model_route.is_some()
            && worker.models.configured(run.org_id)
        {
            let history = worker.history(run, &delivery.credential, op, run.input.start_new_task);
            let request = business::explanation::Request::new(&run.input.text, &answer);
            let revision = delivery.review.version();
            let text = match worker
                .models
                .explain(&worker.db, run, &history, &request, revision)
                .await
            {
                Ok(text) => text,
                Err(
                    Error::Budget
                    | Error::SubjectModelBudget
                    | Error::Blocked
                    | Error::Conflict("HISTORY_CHANGED"),
                ) => None,
                Err(error) => return Err(error),
            };
            delivery = worker.delivery(run, claim).await?;
            if delivery.review.version() != revision {
                (answer, evidence) = source.project(&delivery.review)?;
            } else if let Some(text) = text
                && delivery.review.allows_explanation(&text)?
            {
                answer.explanation = Some(business::explanation::Explanation::new(text, &answer));
            }
        }
        delivery.commit(&answer, &evidence).await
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

    fn exhausted(&self, error: &Error) -> bool {
        matches!(error, Error::Budget)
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

fn plan_business_query(
    contract: i16,
    input: &Input,
    prior: Option<&Plan>,
    output: &IntentOutput,
    calendar: business::Calendar,
    warehouse: Option<Uuid>,
    continue_confirmed: bool,
    scopes: &[String],
) -> Plan {
    let inferred = match output.intent {
        Some(IntentDecision::Business(intent)) => Some(intent),
        _ => None,
    };
    let mut plan = business::plan_query(
        input,
        prior,
        inferred,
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
        plan.filter_outstanding(&input.text, prior);
    }
    if contract >= db::ANALYSIS_CONTRACT {
        business::analysis::apply(&mut plan, output.analysis.as_ref(), prior, scopes);
        if continue_confirmed || output.unsupported_conditions {
            plan.require_supported_followup(&input.text, output.unsupported_conditions);
        }
    }
    plan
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
    .ok_or(Error::InvalidCalendar)?;
    Ok(business::Calendar {
        received_at,
        timezone: timezone.parse().map_err(|_| Error::InvalidCalendar)?,
        week,
        turn,
        revision,
        previous_accounting_period: previous_accounting_period.map(|period| period.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_turn(text: &str, response: Value, base: Option<(Uuid, &Plan)>, turn: i64) -> Plan {
        let input = serde_json::from_value(json!({"text":text})).unwrap();
        let prior = base.map(|(_, plan)| plan);
        let output: IntentOutput = serde_json::from_value(response).unwrap();
        let output = output.resolve_followup(&input, prior);
        let continued = output.is_continuation();
        let calendar = calendar(
            "2026-11-22T15:59:00Z".parse().unwrap(),
            "Asia/Shanghai",
            0,
            turn,
            1,
            None,
        )
        .unwrap();
        let mut plan = plan_business_query(
            db::CURRENT_CONTRACT,
            &input,
            prior.filter(|_| continued),
            &output,
            calendar,
            None,
            continued,
            &["finance.items.read".into(), "psi.order.read".into()],
        );
        plan.bind_task(Uuid::new_v4(), base.filter(|_| plan.uses_previous));
        plan
    }

    #[test]
    fn account_query_resolves_requested_fields_against_own_membership_sources() {
        let input =
            serde_json::from_value(json!({"text":"我的账号状态，以及我是什么企业角色"})).unwrap();
        let scopes = ["account.self.read".into(), "psi.inventory.read".into()];
        let plan = |fields: Value| {
            let output =
                serde_json::from_value(json!({"intent":"account","account_fields":fields}))
                    .unwrap();
            plan_business_query(
                db::CURRENT_CONTRACT,
                &input,
                None,
                &output,
                calendar(
                    "2026-11-22T15:59:00Z".parse().unwrap(),
                    "Asia/Shanghai",
                    0,
                    1,
                    1,
                    None,
                )
                .unwrap(),
                None,
                false,
                &scopes,
            )
        };
        let both = plan(json!(["status", "organization_roles"]));
        assert_eq!(
            both.calls.iter().map(|call| call.tool).collect::<Vec<_>>(),
            [Tool::AccountSelfStatus, Tool::PsiSelfOrganization]
        );
        assert!(both.missing[0].contains("财务角色"));
        let roles = plan(json!(["organization_roles"]));
        assert_eq!(roles.calls.len(), 1);
        assert_eq!(roles.calls[0].args, json!({}));
        let status = plan(Value::Null);
        assert_eq!(status.calls.len(), 1);
        assert_eq!(status.calls[0].tool, Tool::AccountSelfStatus);
        assert!(status.missing.is_empty());

        let followup =
            serde_json::from_value(json!({"text":"那能确认我在这个企业的哪些岗位吗？"})).unwrap();
        let output: IntentOutput =
            serde_json::from_value(json!({"intent":"account","followup":true,
            "account_fields":["organization_roles"]}))
            .unwrap();
        let output = output.resolve_followup(&followup, Some(&both));
        assert!(output.is_continuation());
        assert_eq!(
            output.intent,
            Some(IntentDecision::Business(Intent::Account))
        );

        let org = Uuid::new_v4();
        let call = &both.calls[1];
        let mut receipt = json!({"source":"psi-server","coverage":"complete","org_id":org,
            "read_at":"2026-11-22T15:59:00Z","active":true,"roles":["warehouse_supervisor"]});
        let (evidence, facts, _) = business::check_result(call, &receipt, None, org, None).unwrap();
        assert_eq!(facts[0].value, "仓储主管");
        assert!(evidence.current_cost(&receipt, org).is_ok());
        assert!(business::check_result(call, &receipt, None, Uuid::new_v4(), None).is_err());
        receipt["roles"] = json!(["warehouse_operator"]);
        assert!(matches!(
            evidence.current_cost(&receipt, org),
            Err(Error::Hidden)
        ));
        receipt.as_object_mut().unwrap().remove("roles");
        assert!(matches!(
            business::check_result(call, &receipt, None, org, None),
            Err(Error::SourceMissing)
        ));
    }

    #[test]
    fn recall_reason_followup_keeps_the_original_batch_and_warehouse() {
        let lot = Uuid::new_v4();
        let warehouse = Uuid::new_v4();
        let original = Plan::empty(
            Some(Intent::RecallReason),
            business::Filters {
                reference: Some(business::Reference {
                    kind: business::ReferenceKind::Lot,
                    id: lot,
                }),
                warehouse_ids: vec![warehouse],
                ..Default::default()
            },
        );
        let original_run = Uuid::new_v4();
        for response in [
            json!({"intent":"continue_query"}),
            json!({"intent":"recall_reason","followup":true}),
            json!({"intent":"recall_reason"}),
            json!({"intent":"recall_reason","followup":false}),
        ] {
            let plan = plan_turn(
                "有没有更具体的召回原因？",
                response,
                Some((original_run, &original)),
                2,
            );
            assert_eq!(plan.intent, Some(Intent::RecallReason));
            let [call] = plan.calls.as_slice() else {
                panic!("expected one recall query")
            };
            assert_eq!(call.tool, Tool::LotTrace);
            assert_eq!(
                call.args,
                json!({"lot_id":lot,"warehouse_ids":[warehouse],"recall_only":true,"limit":25})
            );
        }

        let input = serde_json::from_value(json!({"text":"看完整的批次追溯"})).unwrap();
        let output: IntentOutput =
            serde_json::from_value(json!({"intent":"lot","followup":true})).unwrap();
        assert_eq!(
            output.resolve_followup(&input, Some(&original)).intent,
            Some(IntentDecision::Business(Intent::Lot))
        );

        let fresh_lot = Uuid::new_v4();
        for input in [
            json!({"text":"请查召回原因","start_new_task":true}),
            json!({"text":format!("请查看 {fresh_lot} 的召回原因")}),
            json!({"text":"请查召回原因","context":{"reference":{"kind":"lot","id":fresh_lot}}}),
        ] {
            let input = serde_json::from_value(input).unwrap();
            let output: IntentOutput =
                serde_json::from_value(json!({"intent":"recall_reason"})).unwrap();
            assert!(
                !output
                    .resolve_followup(&input, Some(&original))
                    .is_continuation()
            );
        }

        let selected = serde_json::from_value(json!({
            "text":"请查这条记录的召回原因",
            "context":{"reference":{"kind":"lot","id":lot}}
        }))
        .unwrap();
        let output: IntentOutput =
            serde_json::from_value(json!({"intent":"recall_reason","followup":true})).unwrap();
        assert!(!output.resolve_followup(&selected, None).is_continuation());
    }

    #[test]
    fn verification_accepts_the_exact_amount_quoted_by_the_user() {
        let text = "记录 1 · 未核销\n144.00元\n\n你回答的不对啊";
        let output: IntentOutput =
            serde_json::from_value(json!({"intent":"verify_previous","quoted_amount":"144.00"}))
                .unwrap();
        assert_eq!(
            output.intent,
            Some(IntentDecision::Assistant(AssistantIntent::VerifyPrevious))
        );
        assert_eq!(
            business::normalize_quoted_amount(text, output.quoted_amount.as_deref().unwrap()),
            Some("144.00".to_string())
        );
        assert_eq!(business::normalize_quoted_amount(text, "44.00"), None);
        assert_eq!(business::normalize_quoted_amount(text, "100.00"), None);
        assert_eq!(
            business::normalize_quoted_amount("引用金额 1,234.5 元", "1,234.5"),
            Some("1234.50".to_string())
        );
    }

    #[test]
    fn extreme_finance_question_identifies_the_record_and_respects_the_named_book() {
        let payable = plan_turn("查看未核销的应付款", json!({"intent":"payables"}), None, 1);
        let decision = json!({"intent":"receivables","analysis":{"operation":"max","metric":"receivables_balance"}});
        let previous = Some((Uuid::new_v4(), &payable));
        let amount = plan_turn("目前最大的应收额是多少", decision.clone(), previous, 2);
        assert!(
            amount.calls[0].args["aggregate"]
                .get("include_record")
                .is_none()
        );

        let plan = plan_turn(
            "目前最大的应收额是哪笔",
            json!({"intent":"receivables","analysis":{
                "operation":"max","metric":"receivables_balance","include_record":true
            }}),
            previous,
            2,
        );
        let call = &plan.calls[0];
        assert!(plan.based_on_run_id.is_none());
        assert_eq!(call.args["book"], "customer");
        assert_eq!(call.args["direction"], "debit");
        assert_eq!(
            call.args["aggregate"],
            json!({
                "operation":"max", "field":"unapplied_minor","include_record":true
            })
        );
        assert!(call.tool.validate(&call.args).is_ok());
        let item = Uuid::new_v4();
        let mut receipt = json!({"source":"finance-server","read_at":"2026-11-22T15:59:00Z",
            "coverage":"complete","data":{"mode":"realtime","scope":call.args,
            "summary":{"currency":"CNY","value":"10000","item_count":5,
                "record":{"item_id":item,"doc_id":Uuid::new_v4(),"posting_id":Uuid::new_v4(),
                    "book":"customer","direction":"debit","currency":"CNY","unapplied_minor":"10000",
                    "value":"10000","tied_count":2}}}});
        let org = Uuid::new_v4();
        let (evidence, facts, missing) =
            business::check_result(call, &receipt, None, org, plan.intent).unwrap();
        let answer = Answer::render(facts, &[evidence], missing);
        assert!(answer.text.contains("未核销应收款最大金额：100.00元"));
        assert!(answer.text.contains(&format!("往来项目编号：{item}")));
        assert!(answer.text.contains("并列记录：2 笔，展示其中 1 笔"));
        receipt["data"]["summary"]["record"]["book"] = json!("supplier");
        assert!(business::check_result(call, &receipt, None, org, plan.intent).is_err());
        receipt["data"]["summary"] =
            json!({"currency":"CNY","value":null,"item_count":0,"record":null});
        let (_, facts, _) = business::check_result(call, &receipt, None, org, plan.intent).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].value, "无匹配记录");
    }

    #[test]
    fn consecutive_queries_preserve_scope_and_normalize_both_continuation_responses() {
        let partner = Uuid::new_v4();
        let total_id = Uuid::new_v4();
        let initial = plan_turn(
            &format!("截至 2026-11-21 的往来单位 {partner} 未核销应收款总额"),
            json!({"intent":"receivables","analysis":{"operation":"sum","metric":"receivables_balance"}}),
            None,
            1,
        );
        let initial: Plan = serde_json::from_value(serde_json::to_value(initial).unwrap()).unwrap();
        let total_args = &initial.calls[0].args;
        assert_eq!(total_args["aggregate"]["operation"], "sum");
        assert_eq!(
            initial.continuation_summary()["analysis"]["operation"],
            "sum"
        );
        assert!(
            !initial
                .continuation_summary()
                .to_string()
                .contains(&partner.to_string())
        );
        let continued = plan_turn(
            "给我一个列表",
            json!({"intent":"continue_query","analysis":{"operation":"detail"}}),
            Some((total_id, &initial)),
            2,
        );
        assert!(continued.clarification.is_none());
        assert_eq!(continued.based_on_run_id, Some(total_id));
        assert_eq!(continued.task_id, initial.task_id);
        assert_eq!(continued.calls[0].args["outstanding"], true);
        assert_eq!(continued.calls[0].args["partner_id"], json!(partner));
        assert_eq!(continued.calls[0].args["as_of"], total_args["as_of"]);
        assert!(continued.calls[0].args.get("aggregate").is_none());
        let detail_id = Uuid::new_v4();
        let continued: Plan =
            serde_json::from_value(serde_json::to_value(continued).unwrap()).unwrap();
        for response in [
            json!({"intent":"continue_query"}),
            json!({"intent":"receivables","followup":true}),
        ] {
            let next = plan_turn("只看未核销", response, Some((detail_id, &continued)), 3);
            assert!(next.clarification.is_none());
            assert_eq!(next.based_on_run_id, Some(detail_id));
            assert_eq!(next.task_id, initial.task_id);
            assert_eq!(next.calls[0].args, continued.calls[0].args);
        }
        let all = plan_turn(
            "包含已核销",
            json!({"intent":"continue_query"}),
            Some((total_id, &initial)),
            2,
        );
        assert!(all.calls[0].args.get("outstanding").is_none());
        assert_eq!(all.calls[0].args["aggregate"]["operation"], "sum");
        let unsupported = plan_turn(
            "给我一个列表，只看金额大于100元的",
            json!({"intent":"continue_query","analysis":{"operation":"detail"}}),
            Some((total_id, &initial)),
            2,
        );
        assert!(unsupported.clarification.is_some());
        assert!(unsupported.calls.is_empty());
        let new_task = plan_turn(
            "查一下本月采购额",
            json!({"intent":"purchase","followup":true}),
            Some((total_id, &initial)),
            2,
        );
        assert_eq!(new_task.intent, Some(Intent::Purchase));
        assert_eq!(new_task.based_on_run_id, None);
        assert_ne!(new_task.task_id, initial.task_id);
    }
}
