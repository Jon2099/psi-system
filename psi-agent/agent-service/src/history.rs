//! Build model history from conversation-owned records and current source projections.
use crate::{
    auth::Credential,
    business::{Answer, Evidence, Fact, Input, Plan, Tool},
    context_cache::{ContextCache, TurnIndex},
    db::{self, Run},
    error::Error,
    evidence_review::{self, Access},
    policy::{Policy, Review as ContentReview},
    tool_client::WorkerTools,
};
use account_delegation_client::AdmissionOperation;
use psi_agent_framework::recall::Visibility;
use psi_agent_framework::{
    Deadline,
    context::{Budget, HistoryContext, SummaryKey, Turn as HistoryTurn, merge_references},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use uuid::Uuid;

const RECENT_LIMIT: usize = 16;
const PAGE_LIMIT: usize = 64;
const FACT_LIMIT: usize = 64;
// Match the size constraint on agent_conversation_summary.items.
const SUMMARY_ITEM_LIMIT: usize = 68;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Key {
    Intent,
    Analysis,
    TimeWindow,
    ComparisonWindow,
    QueryScope,
    Pending,
    Fact(u32),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Reference {
    turn: i64,
    run: Uuid,
    message: Uuid,
    field: Key,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dependencies: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cost: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    watermark: Option<String>,
}

impl Reference {
    fn still_usable(&self, checks: &BTreeMap<(Uuid, Uuid), EvidenceVisibility>) -> bool {
        if self.field == Key::QueryScope && self.dependencies.is_empty() {
            // Older scopes have no links, but any confirmed denial on their turn is relevant.
            return !checks.iter().any(|((run, _), visibility)| {
                *run == self.run && matches!(visibility, Visibility::Hidden)
            });
        }
        !self.evidence.iter().chain(&self.dependencies).any(|id| {
            match checks.get(&(self.run, *id)) {
                Some(Visibility::Hidden) => true,
                Some(Visibility::Visible(access)) => {
                    (self.cost || self.dependencies.contains(id) || self.field == Key::QueryScope)
                        && !access.permits_dependency(self.cost)
                }
                _ => false,
            }
        })
    }
}

#[derive(sqlx::FromRow)]
struct Turn {
    id: Uuid,
    message_id: Uuid,
    turn_seq: i64,
    status: String,
    input: Json<Input>,
    plan: Option<Json<Plan>>,
    answer: Option<Json<Answer>>,
    evidence: Json<Vec<Evidence>>,
}

impl Turn {
    fn reference(&self, field: Key) -> Reference {
        Reference {
            turn: self.turn_seq,
            run: self.id,
            message: self.message_id,
            field,
            evidence: None,
            dependencies: vec![],
            cost: false,
            snapshot: None,
            watermark: None,
        }
    }

    fn conditions(&self, field: Key) -> Option<Value> {
        let plan = self.plan.as_ref()?;
        match field {
            Key::Intent => plan.intent.map(|intent| json!(intent)),
            Key::Analysis => plan.analysis.as_ref().map(|analysis| json!(analysis)),
            Key::TimeWindow => plan.window.as_ref().map(|window| json!(window)),
            Key::ComparisonWindow => plan.comparison.as_ref().map(|window| json!(window)),
            Key::QueryScope
                if !plan.filters.warehouse_ids.is_empty()
                    || !plan.filters.sku_ids.is_empty()
                    || plan.filters.clears_scope()
                    || plan.filters.inventory_grouping.is_some()
                    || plan.filters.reference.is_some() =>
            {
                Some(json!(plan.filters))
            }
            Key::Pending if self.status == "clarification" => Some(json!(true)),
            _ => None,
        }
    }

    fn references(&self) -> Vec<Reference> {
        let mut items: Vec<_> = [
            Key::Intent,
            Key::Analysis,
            Key::TimeWindow,
            Key::ComparisonWindow,
            Key::QueryScope,
            Key::Pending,
        ]
        .into_iter()
        .filter(|key| self.conditions(*key).is_some())
        .map(|key| self.reference(key))
        .collect();
        let Some(answer) = &self.answer else {
            return items;
        };
        if let Some(scope) = items.iter_mut().find(|item| item.field == Key::QueryScope)
            && let Some(evidence) = Self::scope_evidence(answer)
        {
            scope.dependencies = evidence;
        }
        for (index, fact) in answer.facts.iter().enumerate() {
            let Some(source) = self
                .evidence
                .0
                .iter()
                .find(|item| item.id == fact.evidence_id)
            else {
                continue;
            };
            let mut item = self.reference(Key::Fact(index as u32));
            item.evidence = Some(fact.evidence_id);
            item.dependencies = fact.dependencies.clone();
            item.cost = fact.cost;
            item.snapshot = source.snapshot;
            item.watermark = source.source_watermark.clone();
            items.push(item);
        }
        items
    }

    fn scope_evidence(answer: &Answer) -> Option<Vec<Uuid>> {
        answer
            .evidence
            .iter()
            .map(|entry| Uuid::parse_str(entry["evidence_id"].as_str()?).ok())
            .collect()
    }

    fn fact(&self, item: &Reference) -> Option<(&Fact, &Evidence)> {
        let Key::Fact(index) = item.field else {
            return None;
        };
        let fact = self.answer.as_ref()?.facts.get(index as usize)?;
        let source = self
            .evidence
            .0
            .iter()
            .find(|source| source.id == fact.evidence_id)?;
        (item.evidence == Some(fact.evidence_id)
            && item.snapshot == source.snapshot
            && item.watermark == source.source_watermark
            && item.cost == fact.cost
            && item.dependencies == fact.dependencies)
            .then_some((fact, source))
    }

    fn content_visible(&self, review: &ContentReview) -> bool {
        review.value(&self.input.0).is_ok()
            && self.answer.as_ref().is_none_or(|answer| {
                if self.status == "clarification" {
                    review.check(&answer.text).is_ok()
                } else {
                    review.masked_text(&answer.text).is_ok()
                }
            })
    }

    fn content_facts(&self, review: &ContentReview) -> Option<Vec<Option<Fact>>> {
        if !self.content_visible(review) {
            return None;
        }
        let Some(answer) = &self.answer else {
            return Some(vec![]);
        };
        let mut hidden = BTreeSet::new();
        for evidence in &self.evidence.0 {
            if review.evidence_masked(evidence).ok()? {
                hidden.insert(evidence.id);
            }
        }
        review.facts(&answer.facts, &mut hidden).ok()
    }
}

#[derive(sqlx::FromRow)]
struct Summary {
    revision: i64,
    covered_through: i64,
    source_revision: i64,
    policy_revision: i64,
    items: Json<Vec<Reference>>,
}

pub type ModelHistory = HistoryContext<Value>;

pub struct Prepared {
    pub context: ModelHistory,
    pub source_revision: i64,
    pub policy_revision: i64,
}

pub struct History<'a> {
    pub db: &'a PgPool,
    pub cache: &'a ContextCache,
    pub run: &'a Run,
    pub policy: &'a Policy,
    pub tools: &'a WorkerTools,
    pub credential: &'a Credential,
    pub operation: &'a AdmissionOperation,
    pub starts_task: bool,
}

type EvidenceVisibility = Visibility<Access>;

const TURN_COLUMNS: &str = "r.id,r.message_id,r.turn_seq,r.status,
    case when payload.readable then r.input else '{\"text\":\"\"}'::jsonb end as input,
    case when payload.readable then r.plan end as plan,
    case when payload.readable then r.answer end as answer,
    coalesce(case when payload.readable then (select jsonb_agg(e.descriptor order by e.id)
        from agent_evidence e where e.run_id=r.id) end,'[]') as evidence";
const PAYLOAD: &str = "cross join lateral (select
    r.contract_version=any($5) and r.status in ('completed','clarification') as readable) payload";
const SCOPE: &str =
    "c.id=$1 and c.org_id=$2 and c.issuer=$3 and c.subject=$4 and c.deleted_at is null";
const TERMINAL: &str = "r.status in ('completed','clarification','failed','cancelled')";

impl History<'_> {
    pub(crate) async fn review_finance_amount(
        &self,
        amount: &str,
        source_revision: i64,
    ) -> Result<String, Error> {
        let turns = self.turns(None, source_revision).await?;
        let review = self.policy.review(
            self.run.org_id,
            Some(self.run.id),
            "verify_previous_finance_result",
        )?;
        let mut latest_book = None;
        let mut matches = BTreeSet::new();
        let mut checks = BTreeMap::new();
        for row in turns.iter().take(RECENT_LIMIT) {
            if row.status != "completed" {
                continue;
            }
            let review = review.for_run(row.id);
            let Some(facts) = row.content_facts(&review) else {
                continue;
            };
            for reference in row.references() {
                let Some((fact, source)) = row.fact(&reference) else {
                    continue;
                };
                if source.call.tool != Tool::FinanceOpenItems {
                    continue;
                }
                let book = match source.call.args["book"].as_str() {
                    Some("customer") => "应收",
                    Some("supplier") => "应付",
                    _ => continue,
                };
                let quoted = fact.unit.as_deref() == Some("元")
                    && fact.label.ends_with("· 未核销")
                    && fact.value == amount
                    && !matches.contains(book);
                if (latest_book.is_some() && !quoted)
                    || !matches!(
                        self.project_reference(
                            &reference,
                            row,
                            &review,
                            &facts,
                            &mut checks,
                            Deadline(self.run.deadline),
                        )
                        .await?,
                        Visibility::Visible(_)
                    )
                {
                    continue;
                }
                latest_book.get_or_insert(book);
                if quoted {
                    matches.insert(book);
                }
            }
        }

        Ok(match (latest_book, matches.first(), matches.len()) {
            (Some(latest), Some(&quoted), 1) if latest != quoted => format!(
                "你引用的 {amount} 元出现在此前的{quoted}未核销明细。最近一轮财务查询查的是{latest}，两轮查询对应不同账簿。"
            ),
            (_, Some(&quoted), 1) => format!(
                "在可核验的{quoted}明细中找到了 {amount} 元的未核销记录。你想核对这笔往来，还是核对上一轮统计的范围？"
            ),
            (_, _, 2..) => format!(
                "应收和应付明细中都找到了 {amount} 元的未核销记录。请指出你引用的是哪一笔。"
            ),
            _ => format!(
                "在本对话可核验的往来明细里暂未找到 {amount} 元。请提供对应的账簿或单据编号。"
            ),
        })
    }

    pub(crate) async fn query_scope_visible(
        &self,
        run: Uuid,
        answer: &Answer,
    ) -> Result<bool, Error> {
        let Some(ids) = Turn::scope_evidence(answer).filter(|ids| !ids.is_empty()) else {
            return Ok(false);
        };
        Ok(matches!(
            self.recall_visibility(run, &ids).await?,
            Visibility::Visible(_)
        ))
    }

    pub(crate) async fn recall_visibility(
        &self,
        run: Uuid,
        ids: &[Uuid],
    ) -> Result<Visibility<()>, Error> {
        let mut checks = BTreeMap::new();
        for id in ids {
            match self
                .verify(run, *id, &mut checks, Deadline(self.run.deadline))
                .await?
            {
                Visibility::Visible(_) => {}
                result => return Ok(result.map(|_| ())),
            }
        }
        // Continuation reuses only the query scope. Fact projection checks current cost access.
        Ok(Visibility::Visible(()))
    }

    pub async fn prepare(
        &self,
        budget: Budget,
        deadline: Deadline,
        measure: impl Fn(&ModelHistory) -> usize,
    ) -> Result<Option<Prepared>, Error> {
        let (org, run) = (self.run.org_id, self.run);
        let review = self.policy.review(org, Some(run.id), "model_history")?;
        review.value(&run.input.0)?;
        let source_revision = self.source_revision().await?;
        let policy_revision = review.version();
        let required = measure(&ModelHistory::default());
        if required > budget.input_limit() {
            return Ok(None);
        }
        if self.starts_task {
            return Ok(Some(Prepared {
                context: ModelHistory::default(),
                source_revision,
                policy_revision,
            }));
        }
        let mut turns = self.turns(None, source_revision).await?;
        let truncated = turns.len() > RECENT_LIMIT;
        turns.truncate(RECENT_LIMIT);
        turns.reverse();
        let latest_task = turns
            .iter()
            .rfind(|row| is_task(&row.status))
            .map(|row| row.turn_seq);
        let mut assessments = BTreeMap::new();
        let mut recent = Vec::new();
        // Check latest first so the optional budget goes to the most relevant turns.
        for row in turns.iter().rev() {
            let recent_deadline = if assessments.len() >= 2 {
                Deadline(chrono::Utc::now())
            } else {
                deadline
            };
            recent.push(HistoryTurn {
                sequence: row.turn_seq,
                visible: self
                    .project_turn(
                        row,
                        &review.for_run(row.id),
                        &mut assessments,
                        recent_deadline,
                        Some(row.turn_seq) == latest_task,
                    )
                    .await?,
            });
        }
        if truncated {
            assessments.retain(|_, visibility| !matches!(visibility, Visibility::Unavailable));
        }
        recent.reverse();
        let plan = budget
            .plan(required, &recent, run.turn_seq - 1, truncated, &measure)
            .ok_or(Error::Budget)?;

        let stored = self.summary().await?;
        let mut wrote = false;
        let mut summary = Vec::new();
        if let Some(boundary) = plan.summary_through {
            let usable = stored.as_ref().filter(|s| {
                s.covered_through <= boundary
                    && s.source_revision == source_revision
                    && s.policy_revision == policy_revision
            });
            let from = usable.map_or(0, |s| s.covered_through);
            let mut refs: Vec<_> = usable
                .into_iter()
                .flat_map(|s| &s.items.0)
                .filter(|item| (1..=from).contains(&item.turn))
                .cloned()
                .collect();
            let mut last = from;
            while last < boundary {
                if deadline.remaining().is_none() {
                    return Err(Error::Budget);
                }
                let page = self.turns(Some((last, boundary)), source_revision).await?;
                if page.is_empty() {
                    return Err(Error::Conflict("HISTORY_CHANGED"));
                }
                for row in page {
                    if row.turn_seq != last + 1 {
                        return Err(Error::Conflict("HISTORY_CHANGED"));
                    }
                    last = row.turn_seq;
                    if is_task(&row.status) {
                        refs.retain(|item| item.field != Key::Pending);
                    }
                    if row.plan.is_some() && row.content_visible(&review.for_run(row.id)) {
                        merge(&mut refs, row.references());
                    }
                }
            }
            let by_turn = self.referenced_turns(&refs).await?;
            let mut projected_facts = BTreeMap::new();
            let mut survivors = Vec::with_capacity(refs.len());
            for item in refs.into_iter().rev() {
                let Some(row) = by_turn
                    .get(&item.run)
                    .filter(|row| row.turn_seq == item.turn && row.message_id == item.message)
                else {
                    continue;
                };
                let prior = review.for_run(row.id);
                let Some(facts) = projected_facts
                    .entry(row.id)
                    .or_insert_with(|| row.content_facts(&prior))
                    .as_ref()
                else {
                    continue;
                };
                let projection = self
                    .project_reference(&item, row, &prior, facts, &mut assessments, deadline)
                    .await?;
                if matches!(projection, Visibility::Hidden) {
                    continue;
                }
                if let Visibility::Visible(value) = projection
                    && (item.field != Key::Pending
                        || latest_task.is_none_or(|turn| turn <= item.turn))
                {
                    summary.push((item.turn, item.field, value));
                }
                survivors.push(item);
            }
            survivors.reverse();
            // A wider model can use a shorter prefix for this request.
            if stored.as_ref().is_none_or(|old| {
                old.covered_through <= last
                    || old.source_revision != source_revision
                    || old.policy_revision != policy_revision
            }) {
                wrote = true;
                self.persist(
                    stored.as_ref(),
                    last,
                    source_revision,
                    policy_revision,
                    survivors,
                )
                .await?;
            }
        }

        if !wrote && let Some(old) = stored.as_ref() {
            let stale =
                old.source_revision != source_revision || old.policy_revision != policy_revision;
            let items = if stale {
                vec![]
            } else {
                old.items
                    .0
                    .iter()
                    .filter(|item| item.still_usable(&assessments))
                    .cloned()
                    .collect()
            };
            self.persist(
                Some(old),
                if stale { 0 } else { old.covered_through },
                source_revision,
                policy_revision,
                items,
            )
            .await?;
        }
        if self.policy.revision()? != policy_revision
            || self.source_revision().await? != source_revision
        {
            return Err(Error::Conflict("HISTORY_CHANGED"));
        }
        Ok(plan
            .finish(&summary, |field| matches!(field, Key::Fact(_)), measure)
            .map(|context| Prepared {
                context,
                source_revision,
                policy_revision,
            }))
    }

    pub(crate) async fn source_revision(&self) -> Result<i64, Error> {
        let query = format!("select history_revision from agent_conversation c where {SCOPE}");
        sqlx::query_scalar(&query)
            .bind(self.run.conversation_id)
            .bind(self.run.org_id)
            .bind(&self.run.issuer)
            .bind(self.run.subject)
            .fetch_optional(self.db)
            .await?
            .ok_or(Error::LostLease)
    }

    async fn turns(
        &self,
        range: Option<(i64, i64)>,
        source_revision: i64,
    ) -> Result<Vec<Turn>, Error> {
        let recent = range.is_none();
        let (from, through) = range.unwrap_or((0, self.run.turn_seq - 1));
        let limit = if recent { RECENT_LIMIT + 1 } else { PAGE_LIMIT };
        let scope = self.cache.scope(
            self.run.org_id,
            &self.run.issuer,
            self.run.subject,
            self.run.conversation_id,
        );
        if let Some(cache) = &scope
            && let Some(index) = cache.get(source_revision, from, through, recent).await
            && (1..=limit).contains(&index.len())
        {
            let ids: Vec<_> = index.iter().map(|row| row.id).collect();
            let rows = self
                .read_page(from, through, recent, limit, Some(ids))
                .await?;
            if rows.len() == index.len()
                && rows
                    .iter()
                    .zip(&index)
                    .all(|(row, cached)| row.id == cached.id && row.turn_seq == cached.sequence)
            {
                tracing::debug!(recent, "agent context cache hit");
                return Ok(rows);
            }
        }

        let rows = self.read_page(from, through, recent, limit, None).await?;
        if !rows.is_empty()
            && let Some(cache) = scope
        {
            let index: Vec<_> = rows
                .iter()
                .map(|row| TurnIndex {
                    id: row.id,
                    sequence: row.turn_seq,
                })
                .collect();
            cache
                .put(source_revision, from, through, recent, &index)
                .await;
        }
        Ok(rows)
    }

    async fn read_page(
        &self,
        from: i64,
        through: i64,
        recent: bool,
        limit: usize,
        ids: Option<Vec<Uuid>>,
    ) -> Result<Vec<Turn>, Error> {
        let order = if recent { "desc" } else { "asc" };
        let filter = ids.as_ref().map_or("", |_| "and r.id=any($9)");
        let sql = format!("select {TURN_COLUMNS} from agent_run r join agent_conversation c on c.id=r.conversation_id
            {PAYLOAD} where {SCOPE} and {TERMINAL} and r.turn_seq>$6 and r.turn_seq<=$7 {filter} order by r.turn_seq {order} limit $8");
        let mut query = sqlx::query_as(&sql)
            .bind(self.run.conversation_id)
            .bind(self.run.org_id)
            .bind(&self.run.issuer)
            .bind(self.run.subject)
            .bind(db::SUPPORTED_CONTRACTS)
            .bind(from)
            .bind(through)
            .bind(limit as i64);
        if let Some(ids) = ids {
            query = query.bind(ids);
        }
        Ok(query.fetch_all(self.db).await?)
    }

    async fn referenced_turns(&self, refs: &[Reference]) -> Result<BTreeMap<Uuid, Turn>, Error> {
        let ids: Vec<_> = refs
            .iter()
            .map(|item| item.run)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let query=format!("select {TURN_COLUMNS} from agent_run r join agent_conversation c on c.id=r.conversation_id
            {PAYLOAD} where {SCOPE} and {TERMINAL} and r.id=any($6) and r.turn_seq<$7");
        let rows: Vec<Turn> = sqlx::query_as(&query)
            .bind(self.run.conversation_id)
            .bind(self.run.org_id)
            .bind(&self.run.issuer)
            .bind(self.run.subject)
            .bind(db::SUPPORTED_CONTRACTS)
            .bind(ids)
            .bind(self.run.turn_seq)
            .fetch_all(self.db)
            .await?;
        Ok(rows.into_iter().map(|row| (row.id, row)).collect())
    }

    async fn summary(&self) -> Result<Option<Summary>, Error> {
        let query=format!("select s.revision,s.covered_through,s.source_revision,s.policy_revision,s.items
            from agent_conversation_summary s join agent_conversation c on (s.org_id,s.conversation_id)=(c.org_id,c.id)
            where {SCOPE}");
        Ok(sqlx::query_as(&query)
            .bind(self.run.conversation_id)
            .bind(self.run.org_id)
            .bind(&self.run.issuer)
            .bind(self.run.subject)
            .fetch_optional(self.db)
            .await?)
    }

    async fn persist(
        &self,
        before: Option<&Summary>,
        through: i64,
        source: i64,
        policy: i64,
        items: Vec<Reference>,
    ) -> Result<(), Error> {
        let mut tx = self.db.begin().await?;
        db::fence_history(&mut tx, self.run, source).await?;
        if self.policy.revision()? != policy {
            return Err(Error::Conflict("HISTORY_CHANGED"));
        }
        if before.is_some_and(|old| {
            old.covered_through == through
                && old.source_revision == source
                && old.policy_revision == policy
                && old.items.0 == items
        }) {
            return Ok(());
        }
        let affected = if let Some(before) = before {
            sqlx::query(
                "update agent_conversation_summary set revision=revision+1,covered_through=$3,
                source_revision=$4,policy_revision=$5,items=$6,updated_at=clock_timestamp()
                where org_id=$1 and conversation_id=$2 and revision=$7",
            )
            .bind(self.run.org_id)
            .bind(self.run.conversation_id)
            .bind(through)
            .bind(source)
            .bind(policy)
            .bind(Json(items))
            .bind(before.revision)
            .execute(&mut *tx)
            .await?
        } else {
            sqlx::query("insert into agent_conversation_summary(org_id,conversation_id,revision,covered_through,
                source_revision,policy_revision,items) values($1,$2,1,$3,$4,$5,$6) on conflict do nothing")
                .bind(self.run.org_id).bind(self.run.conversation_id).bind(through).bind(source).bind(policy)
                .bind(Json(items)).execute(&mut *tx).await?
        };
        if affected.rows_affected() != 1 {
            return Err(Error::Conflict("HISTORY_CHANGED"));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn project_turn(
        &self,
        row: &Turn,
        review: &ContentReview,
        checks: &mut BTreeMap<(Uuid, Uuid), EvidenceVisibility>,
        deadline: Deadline,
        latest_task: bool,
    ) -> Result<Option<Value>, Error> {
        if row.plan.is_none() || !is_task(&row.status) {
            return Ok(None);
        }
        let Some(facts) = row.content_facts(review) else {
            return Ok(None);
        };
        let mut values = Vec::new();
        let references = row.references();
        let bound_facts = references
            .iter()
            .filter(|item| matches!(item.field, Key::Fact(_)))
            .count();
        let mut complete = bound_facts > 0 && bound_facts == facts.len();
        for item in references {
            if item.field == Key::Pending && !latest_task {
                continue;
            }
            match self
                .project_reference(&item, row, review, &facts, checks, deadline)
                .await?
            {
                Visibility::Visible(value) => values.push(value),
                Visibility::Hidden | Visibility::Unavailable => complete = false,
            }
        }
        if values.is_empty() {
            return Ok(None);
        }
        // Decisions can inherit verified fields. Free-text history is omitted when a field cannot be rechecked.
        let question = complete.then_some(&row.input.text);
        Ok(Some(
            json!({"turn":row.turn_seq,"question":question,"fields":values}),
        ))
    }

    async fn project_reference(
        &self,
        item: &Reference,
        row: &Turn,
        review: &ContentReview,
        facts: &[Option<Fact>],
        checks: &mut BTreeMap<(Uuid, Uuid), EvidenceVisibility>,
        deadline: Deadline,
    ) -> Result<Visibility<Value>, Error> {
        let value = if let Key::Fact(index) = item.field {
            let Some((_, source)) = row.fact(item) else {
                return Ok(Visibility::Hidden);
            };
            let Some(fact) = facts.get(index as usize).and_then(Option::as_ref) else {
                return Ok(Visibility::Hidden);
            };
            match self
                .verify(row.id, fact.evidence_id, checks, deadline)
                .await?
            {
                Visibility::Visible(access) if access.permits_fact(fact) => {}
                Visibility::Visible(_) | Visibility::Hidden => return Ok(Visibility::Hidden),
                Visibility::Unavailable => return Ok(Visibility::Unavailable),
            }
            for id in &fact.dependencies {
                match self.verify(row.id, *id, checks, deadline).await? {
                    Visibility::Visible(access) if access.permits_dependency(fact.cost) => {}
                    Visibility::Visible(_) | Visibility::Hidden => return Ok(Visibility::Hidden),
                    Visibility::Unavailable => return Ok(Visibility::Unavailable),
                }
            }
            let mut value = json!({"field":"fact","label":fact.label,"value":fact.value,"unit":fact.unit,
                "source":source.call.tool.source(),"read_at":source.read_at});
            if let Some(window) = &source.window {
                value["window"] = json!({"start":window.start_inclusive,"end":window.end_exclusive,"timezone":window.timezone});
            }
            if let Some(cutoff) = &source.cutoff {
                value["cutoff"] = json!(cutoff);
            }
            value
        } else {
            if item.field == Key::QueryScope {
                let Some(answer) = row.answer.as_ref() else {
                    return Ok(Visibility::Unavailable);
                };
                let Some(evidence) = Turn::scope_evidence(answer) else {
                    return Ok(Visibility::Hidden);
                };
                if evidence.is_empty() {
                    return Ok(Visibility::Unavailable);
                }
                for id in evidence {
                    match self.verify(row.id, id, checks, deadline).await? {
                        Visibility::Visible(access) if access.permits_dependency(false) => {}
                        Visibility::Visible(_) | Visibility::Hidden => {
                            return Ok(Visibility::Hidden);
                        }
                        Visibility::Unavailable => return Ok(Visibility::Unavailable),
                    }
                }
            }
            let Some(value) = row.conditions(item.field) else {
                return Ok(Visibility::Hidden);
            };
            json!({"field":item.field,"value":value})
        };
        if review.value(&value).is_err() {
            return Ok(Visibility::Hidden);
        }
        Ok(Visibility::Visible(json!({"turn":item.turn,"data":value})))
    }

    async fn verify(
        &self,
        run: Uuid,
        id: Uuid,
        checks: &mut BTreeMap<(Uuid, Uuid), EvidenceVisibility>,
        deadline: Deadline,
    ) -> Result<EvidenceVisibility, Error> {
        if let Some(check) = checks.get(&(run, id)) {
            return Ok(check.clone());
        }
        let evidence: Option<Json<Evidence>> =
            sqlx::query_scalar("select descriptor from agent_evidence where run_id=$1 and id=$2")
                .bind(run)
                .bind(id)
                .fetch_optional(self.db)
                .await?;
        let visible = if let Some(Json(evidence)) = evidence {
            let call = evidence.review_call();
            let content = self
                .policy
                .review(self.run.org_id, Some(run), "history_source")?;
            if !matches!(
                evidence_review::check_request(&content, &evidence, &call.args),
                Ok(())
            ) {
                Visibility::Hidden
            } else if deadline
                .remaining()
                .is_none_or(|left| left < Duration::from_millis(650))
            {
                Visibility::Unavailable
            } else {
                let item = &evidence;
                let tool = call.tool;
                let check = deadline
                    .within(
                        Duration::from_millis(900),
                        evidence_review::recheck(
                            &content,
                            item,
                            call.args,
                            self.run.org_id,
                            |args| async move {
                                let authorize_send = |_| async {
                                    let current = self.policy.review(
                                        self.run.org_id,
                                        Some(run),
                                        "history_source",
                                    )?;
                                    evidence_review::check_request(&current, item, &args)?;
                                    if !db::reserve_history(self.db, self.run).await? {
                                        return Err(Error::Budget);
                                    }
                                    Ok(())
                                };
                                if self.run.contract_version < db::TOOL_SEND_CONTRACT {
                                    authorize_send(false).await?;
                                    return self
                                        .tools
                                        .call(self.credential, self.operation, tool, &args)
                                        .await;
                                }
                                self.tools
                                    .call_budgeted(
                                        self.credential,
                                        self.operation,
                                        tool,
                                        &args,
                                        authorize_send,
                                    )
                                    .await
                            },
                        ),
                    )
                    .await;
                match check {
                    Some(Ok((_, access))) => Visibility::Visible(access),
                    Some(Err(
                        Error::Blocked | Error::Hidden | Error::Forbidden | Error::Gone(_),
                    )) => Visibility::Hidden,
                    Some(Err(
                        error @ (Error::Unauthorized | Error::LostLease | Error::PolicyUnavailable),
                    )) => {
                        return Err(error);
                    }
                    _ => Visibility::Unavailable,
                }
            }
        } else {
            Visibility::Hidden
        };
        checks.insert((run, id), visible.clone());
        Ok(visible)
    }
}

fn is_task(status: &str) -> bool {
    matches!(status, "completed" | "clarification")
}

fn merge(refs: &mut Vec<Reference>, incoming: Vec<Reference>) {
    let conditions = refs
        .iter()
        .chain(&incoming)
        .map(|item| item.field)
        .filter(|field| !matches!(field, Key::Fact(_)))
        .collect::<BTreeSet<_>>();
    let fact_limit = FACT_LIMIT.min(SUMMARY_ITEM_LIMIT.saturating_sub(conditions.len()));
    merge_references(refs, incoming, fact_limit, |item| match item.field {
        Key::Fact(index) => SummaryKey::Result((item.run, item.message, item.evidence, index)),
        field => SummaryKey::Condition(field),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(turn: i64, field: Key, evidence: Option<Uuid>) -> Reference {
        Reference {
            turn,
            field,
            run: Uuid::from_u128(turn as u128),
            message: Uuid::from_u128(turn as u128 + 1000),
            evidence,
            dependencies: vec![],
            cost: false,
            snapshot: None,
            watermark: None,
        }
    }

    fn warehouse_turn(evidence: &[Uuid]) -> Turn {
        let input: Input = serde_json::from_value(json!({"text":"上周库存",
            "context":{"warehouse_ids":[Uuid::new_v4()]}}))
        .unwrap();
        let plan = crate::business::plan(
            &input,
            None,
            None,
            crate::business::Calendar {
                received_at: "2026-11-28T12:00:00Z".parse().unwrap(),
                timezone: chrono_tz::Asia::Shanghai,
                week: chrono::Weekday::Mon,
                turn: 1,
                revision: 1,
                previous_accounting_period: None,
            },
            None,
        );
        let mut answer = Answer::clarification("测试历史".into());
        answer.evidence = evidence
            .iter()
            .map(|id| json!({"evidence_id":id}))
            .collect();
        Turn {
            id: Uuid::from_u128(1),
            message_id: Uuid::new_v4(),
            turn_seq: 1,
            status: "completed".into(),
            input: Json(input),
            plan: Some(Json(plan)),
            answer: Some(Json(answer)),
            evidence: Json(vec![]),
        }
    }

    #[test]
    fn pruning_a_longer_saved_prefix_drops_only_confirmed_revocations() {
        let [first, second, unrelated] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let row = warehouse_turn(&[first, second]);
        let scope = row
            .references()
            .into_iter()
            .find(|item| item.field == Key::QueryScope)
            .unwrap();
        assert_eq!(scope.dependencies, [first, second]);
        let mut old = serde_json::to_value(&scope).unwrap();
        old.as_object_mut().unwrap().remove("dependencies");
        let legacy: Reference = serde_json::from_value(old).unwrap();
        let quantity = reference(1, Key::Fact(0), Some(second));
        let mut cost = reference(1, Key::Fact(1), Some(second));
        cost.cost = true;

        let mut checks = BTreeMap::from([
            ((row.id, first), Visibility::Unavailable),
            (
                (row.id, second),
                Visibility::Visible(Access::Full { cost: false }),
            ),
            ((Uuid::from_u128(2), first), Visibility::Hidden),
        ]);
        assert!(scope.still_usable(&checks));
        assert!(legacy.still_usable(&checks));
        assert!(quantity.still_usable(&checks));
        assert!(!cost.still_usable(&checks));

        checks.insert((row.id, unrelated), Visibility::Hidden);
        assert!(scope.still_usable(&checks));
        assert!(!legacy.still_usable(&checks));
        checks.insert((row.id, first), Visibility::Hidden);
        assert!(!scope.still_usable(&checks));
        assert!(quantity.still_usable(&checks));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires isolated PostgreSQL and AGENT_CONTENT_POLICY pointing to a valid fixture"]
    async fn wide_model_prunes_an_unavailable_legacy_scope_in_postgres(db: PgPool) {
        let (org, conversation, subject) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let policy = Policy::new().unwrap();
        let policy_revision = policy.revision().unwrap();
        let row = warehouse_turn(&[Uuid::new_v4()]);
        let mut old = row.references();
        old.iter_mut().for_each(|item| item.dependencies.clear());
        let input = json!({"text":"帮我看看还剩多少"});
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "insert into agent_conversation(id,issuer,subject,org_id,next_turn)
            values($1,'fixture',$2,$3,3)",
        )
        .bind(conversation)
        .bind(subject)
        .bind(org)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
            request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,contract_version,plan,answer,status)
            values($1,$2,$3,1,gen_random_uuid(),gen_random_uuid(),'fixture',$4,clock_timestamp(),
            clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,$5,$6,$7,'completed'),
            (gen_random_uuid(),$2,gen_random_uuid(),2,gen_random_uuid(),gen_random_uuid(),'fixture',$8,
            clock_timestamp(),clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,$5,null,null,'queued')")
            .bind(row.id).bind(conversation).bind(row.message_id).bind(row.input)
            .bind(db::CURRENT_CONTRACT).bind(row.plan).bind(row.answer).bind(Json(input))
            .execute(&db).await.unwrap();
        sqlx::query("insert into agent_conversation_summary(org_id,conversation_id,revision,covered_through,
            source_revision,policy_revision,items) values($1,$2,1,1,0,$3,$4)")
            .bind(org).bind(conversation).bind(policy_revision).bind(Json(old))
            .execute(&db).await.unwrap();
        let (run, _) = db::claim(&db).await.unwrap().unwrap();
        let endpoint = tonic::transport::Endpoint::from_static("http://127.0.0.1:1");
        let tools = WorkerTools {
            client: reqwest::Client::new(),
            gateway: "http://127.0.0.1:1".parse().unwrap(),
            delegation: account_delegation_client::DelegationClient::worker(
                endpoint.connect_lazy(),
            ),
        };
        let history = History {
            db: &db,
            cache: &ContextCache::default(),
            run: &run,
            policy: &policy,
            tools: &tools,
            credential: &Credential {
                grant: Uuid::new_v4(),
                subject,
                org,
                client: None,
                token: String::new(),
                scopes: vec![],
                receipt: None,
                expiry: run.deadline.timestamp(),
            },
            operation: &AdmissionOperation::default(),
            starts_task: false,
        };
        for _ in 0..2 {
            // The answer refers to an absent evidence row. No gateway request should be needed.
            let prepared = history
                .prepare(
                    Budget {
                        window: 500_000,
                        output: 80,
                    },
                    Deadline(run.deadline),
                    |content| serde_json::to_vec(content).unwrap().len() + 1024,
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(prepared.context.recent.len(), 1);
            assert!(
                !serde_json::to_string(&prepared.context)
                    .unwrap()
                    .contains("query_scope")
            );
            let saved = history.summary().await.unwrap().unwrap();
            assert_eq!((saved.revision, saved.covered_through), (2, 1));
            assert!(saved.items.0.iter().any(|item| item.field == Key::Intent));
            assert!(
                saved
                    .items
                    .0
                    .iter()
                    .all(|item| item.field != Key::QueryScope)
            );
        }
    }

    #[test]
    fn incremental_prefix_matches_rebuild_and_keeps_only_recent_fact_references() {
        let history: Vec<_> = (1..=80)
            .map(|turn| {
                vec![
                    reference(turn, Key::Intent, None),
                    reference(
                        turn,
                        Key::Fact(0),
                        Some(Uuid::from_u128(turn as u128 + 2000)),
                    ),
                ]
            })
            .collect();
        let build = |first: usize, last: usize, mut items: Vec<Reference>| {
            for turn in &history[first..last] {
                merge(&mut items, turn.clone());
            }
            items
        };
        let incremental = build(40, 80, build(0, 40, vec![]));
        assert_eq!(incremental, build(0, 80, vec![]));
        assert_eq!(incremental.len(), FACT_LIMIT + 1);
        assert_eq!(incremental[0].turn, 17);
        assert_eq!(
            incremental
                .iter()
                .find(|item| item.field == Key::Intent)
                .unwrap()
                .turn,
            80
        );
        let stored = serde_json::to_value(&incremental).unwrap();
        assert!(
            stored
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item.get("value").is_none())
        );
    }

    #[test]
    fn full_summary_keeps_clarification_and_drops_the_oldest_fact() {
        let conditions = [
            Key::Intent,
            Key::TimeWindow,
            Key::ComparisonWindow,
            Key::QueryScope,
        ];
        let mut items = conditions.map(|key| reference(1, key, None)).to_vec();
        for step in 1..=FACT_LIMIT as i64 {
            merge(
                &mut items,
                vec![reference(
                    step,
                    Key::Fact(0),
                    Some(Uuid::from_u128(step as u128)),
                )],
            );
        }
        assert_eq!(items.len(), SUMMARY_ITEM_LIMIT);
        let prefix = items.clone();
        let clarification = vec![
            reference(65, Key::Pending, None),
            reference(65, Key::Intent, None),
        ];
        merge(&mut items, clarification.clone());
        assert_eq!(items.len(), SUMMARY_ITEM_LIMIT);
        assert!(
            conditions
                .into_iter()
                .all(|key| items.iter().any(|item| item.field == key))
        );
        assert!(
            items
                .iter()
                .any(|item| item.turn == 65 && item.field == Key::Pending)
        );
        assert_eq!(
            items
                .iter()
                .find(|item| matches!(item.field, Key::Fact(_)))
                .unwrap()
                .turn,
            2
        );
        let mut replayed = serde_json::from_value(serde_json::to_value(prefix).unwrap()).unwrap();
        merge(&mut replayed, clarification);
        assert_eq!(replayed, items);
    }
}
