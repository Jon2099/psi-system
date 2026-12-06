use crate::{
    auth::fingerprint,
    business::{Answer, HistoryChoice as Choice, HistoryOffer as Offered, Input, Intent, Plan},
    db::Run,
    error::Error,
    policy::Review,
    turn::{ALL, RecallTarget as Target},
};
use psi_agent_framework::time::Window;
use serde_json::json;
use sqlx::{PgPool, types::Json};
use std::collections::BTreeSet;
use uuid::Uuid;

pub const SEARCH_LIMIT: usize = 12;
pub const CHOICE_LIMIT: usize = 3;

pub fn question_excerpt(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect()
}

#[derive(sqlx::FromRow)]
pub struct Source {
    pub id: Uuid,
    turn_seq: i64,
    pub history_revision: i64,
    input: Json<Input>,
    pub plan: Json<Plan>,
    answer: Json<Answer>,
}

pub fn inventory_evidence(answer: &Answer) -> Option<Vec<Uuid>> {
    let ids: Option<Vec<_>> = answer
        .evidence
        .iter()
        .filter(|item| {
            matches!(
                item["tool"].as_str(),
                Some(
                    "inventory_period_summary"
                        | "inventory_loss_ranking"
                        | "inventory_evidence_page"
                ),
            )
        })
        .map(|item| item["evidence_id"].as_str()?.parse().ok())
        .collect();
    ids.filter(|ids| (1..=3).contains(&ids.len()))
}

impl Source {
    pub fn offer(&self, policy: &Review) -> Option<(Offered, Vec<Uuid>)> {
        let content = policy.for_run(self.id);
        content.value(&self.input.0).ok()?;
        content.value(&self.plan.0).ok()?;
        content.masked_text(&self.answer.text).ok()?;
        let evidence = inventory_evidence(&self.answer)?;
        let label = match self.plan.intent? {
            Intent::Inventory => "期末库存",
            Intent::Loss if self.plan.rank_by.is_some() => "净报损排行",
            Intent::Loss => "净报损",
            Intent::InventoryAndLoss => "库存和报损",
            _ => return None,
        };
        let choice = Choice {
            run_id: self.id,
            turn_seq: self.turn_seq,
            label: label.into(),
            question: question_excerpt(&self.input.text),
            window: self.plan.window.clone()?,
            comparison: self.plan.comparison.clone(),
        };
        if std::iter::once(&choice.window)
            .chain(choice.comparison.as_ref())
            .any(|window| {
                !self
                    .answer
                    .evidence
                    .iter()
                    .any(|item| item["window"] == json!(window))
            })
        {
            return None;
        }
        policy.value(&choice).ok()?;
        let fingerprint = fingerprint(serde_json::to_vec(&(&self.plan.0, &evidence)).ok()?);
        Some((
            Offered {
                choice,
                fingerprint,
            },
            evidence,
        ))
    }

    pub fn key(&self) -> Vec<u8> {
        let period = |window: &Window| {
            (
                window.start_inclusive,
                window.end_exclusive,
                window.timezone,
            )
        };
        let warehouses: BTreeSet<_> = self.plan.filters.warehouse_ids.iter().collect();
        let products: BTreeSet<_> = self.plan.filters.sku_ids.iter().collect();
        serde_json::to_vec(&(
            self.plan.intent,
            self.plan.window.as_ref().map(period),
            self.plan.comparison.as_ref().map(period),
            &self.plan.rank_by,
            self.plan.filters.inventory_grouping,
            warehouses,
            products,
            self.plan.filters.clear_warehouse_filter,
            self.plan.filters.clear_sku_filter,
        ))
        .expect("serializable effective conditions")
    }
}

pub async fn sources(
    db: &PgPool,
    run: &Run,
    supported: &[i16],
    target: Target,
) -> Result<Vec<Source>, Error> {
    let (turn, id, intents, limit) = match target {
        Target::Recent(intents) => (None, None, intents, SEARCH_LIMIT as i64 + 1),
        Target::Turn(turn) => (Some(turn), None, ALL, 1),
        Target::Run(id) => (None, Some(id), ALL, 1),
    };
    let intents: Vec<String> = intents
        .iter()
        .map(|intent| {
            serde_json::to_value(intent)
                .ok()
                .and_then(|name| name.as_str().map(str::to_owned))
                .ok_or(Error::Invalid)
        })
        .collect::<Result<_, _>>()?;
    Ok(sqlx::query_as(
        "select r.id,r.turn_seq,c.history_revision,r.input,r.plan,r.answer
         from agent_run r join agent_conversation c on c.id=r.conversation_id
         where c.id=$1 and c.org_id=$2 and c.issuer=$3 and c.subject=$4 and c.deleted_at is null
         and r.turn_seq<$5 and r.status='completed' and r.contract_version=any($6)
         and ($7::bigint is null or r.turn_seq=$7) and ($8::uuid is null or r.id=$8)
         and r.plan->>'intent'=any($9) and jsonb_typeof(r.plan->'window')='object'
         and jsonb_typeof(r.answer->'evidence')='array' and r.answer->'evidence'<>'[]'::jsonb
         order by r.turn_seq desc limit $10",
    )
    .bind(run.conversation_id)
    .bind(run.org_id)
    .bind(&run.issuer)
    .bind(run.subject)
    .bind(run.turn_seq)
    .bind(supported)
    .bind(turn)
    .bind(id)
    .bind(intents)
    .bind(limit)
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn::{LOSS, choice_turn, target};

    #[test]
    fn history_commands_require_an_explicit_reference_or_standalone_choice() {
        assert!(matches!(
            target("请回到第 132 轮。"),
            Some(Target::Turn(132))
        ));
        assert!(matches!(
            target("继续之前的报损查询"),
            Some(Target::Recent(LOSS))
        ));
        assert_eq!(choice_turn("我选第 17 轮"), Some(17));
        assert!(target("查询商品「还是之前那个」的库存").is_none());
        assert!(target("今天的库存").is_none());
        assert!(choice_turn("第 17 轮有几条记录").is_none());
    }
}
