use super::{Answer, Filters, Plan, Tool};
use psi_agent_framework::task::{Origin, merge_condition};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub type Source = Origin<Uuid>;
pub type ConditionSources = BTreeMap<Condition, Source>;
pub type PublicConditions = BTreeMap<Condition, PublicSource>;

#[derive(Clone, Copy, Debug, Deserialize, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    Intent,
    Window,
    Comparison,
    Warehouse,
    Product,
    Grouping,
    Ranking,
    Reference,
    PaymentStatement,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicSource {
    Message,
    Inherited,
    Preference,
    Default,
    Model,
}

impl From<&Source> for PublicSource {
    fn from(source: &Source) -> Self {
        match source {
            Source::Message => Self::Message,
            Source::Inherited { .. } => Self::Inherited,
            Source::Preference => Self::Preference,
            Source::Default => Self::Default,
            Source::Model => Self::Model,
        }
    }
}

pub fn visible_sources(sources: &ConditionSources, answer: &Answer) -> PublicConditions {
    use Condition::*;
    let evidence = &answer.evidence;
    let tool_is = |tool: Tool| evidence.iter().any(|item| item["tool"] == tool.name());
    let inventory = [
        Tool::InventoryPeriodSummary,
        Tool::InventoryLossRanking,
        Tool::InventoryEvidencePage,
    ]
    .into_iter()
    .any(tool_is);
    sources
        .iter()
        .filter(|(field, _)| match field {
            Intent => !evidence.is_empty(),
            Window => evidence.iter().any(|item| {
                (!item["window"].is_null() && item["period_role"] != "comparison")
                    || !item["cutoff"].is_null()
            }),
            Comparison => evidence
                .iter()
                .any(|item| item["period_role"] == "comparison"),
            Warehouse => inventory || tool_is(Tool::LotTrace),
            Product | Grouping => inventory,
            Ranking => tool_is(Tool::InventoryLossRanking),
            Reference => [
                Tool::LotTrace,
                Tool::OrderFulfillment,
                Tool::FinanceOpenItems,
                Tool::FinanceAllocationTrace,
                Tool::FinanceInstructionStatus,
                Tool::PaymentRefundSummary,
                Tool::PaymentOperationStatus,
                Tool::PsiMemberScope,
                Tool::FinanceMemberScope,
            ]
            .into_iter()
            .any(tool_is),
            PaymentStatement => tool_is(Tool::PaymentStatementDifferences),
        })
        .map(|(&field, source)| (field, source.into()))
        .collect()
}

impl Filters {
    pub(super) fn warehouse_scope(&self) -> Option<(&[Uuid], bool)> {
        (!self.warehouse_ids.is_empty() || self.clear_warehouse_filter)
            .then_some((&self.warehouse_ids, self.clear_warehouse_filter))
    }

    pub(super) fn product_scope(&self) -> Option<(&[Uuid], bool)> {
        (!self.sku_ids.is_empty() || self.clear_sku_filter)
            .then_some((&self.sku_ids, self.clear_sku_filter))
    }

    /// The two scope flags are part of the persisted contract. An explicitly empty
    /// scope survives subsequent turns, including ones with a personal default.
    pub(crate) fn inherit(&mut self, prior: Option<&Self>, base: Option<Uuid>) -> ConditionSources {
        let mut sources = ConditionSources::new();
        let mut scope =
            |field, current: Option<(&[Uuid], bool)>, previous: Option<(&[Uuid], bool)>| {
                let (ids, cleared) = merge_condition(&mut sources, field, current, previous, base)
                    .unwrap_or_default();
                (ids.to_vec(), cleared)
            };
        (self.warehouse_ids, self.clear_warehouse_filter) = scope(
            Condition::Warehouse,
            self.warehouse_scope(),
            prior.and_then(Self::warehouse_scope),
        );
        (self.sku_ids, self.clear_sku_filter) = scope(
            Condition::Product,
            self.product_scope(),
            prior.and_then(Self::product_scope),
        );
        self.inventory_grouping = merge_condition(
            &mut sources,
            Condition::Grouping,
            self.inventory_grouping,
            prior.and_then(|filters| filters.inventory_grouping),
            base,
        );
        self.reference = merge_condition(
            &mut sources,
            Condition::Reference,
            self.reference.as_ref(),
            prior.and_then(|filters| filters.reference.as_ref()),
            base,
        )
        .cloned();
        // A payment statement belongs to the current request.
        if self.payment_statement.is_some() {
            sources.insert(Condition::PaymentStatement, Source::Message);
        }
        sources
    }
}

impl Plan {
    pub(super) fn mark(&mut self, condition: Condition, source: Source) {
        self.condition_sources.insert(condition, source);
    }

    pub(super) fn apply_warehouse_preference(&mut self, warehouse: Option<Uuid>) {
        if self.filters.warehouse_scope().is_none()
            && let Some(warehouse) = warehouse
        {
            self.filters.warehouse_ids.push(warehouse);
            self.mark(Condition::Warehouse, Source::Preference);
        }
    }

    // A catalogue reply carries the pending plan forward. The new input replaces
    // only the condition it confirms, even when the same object ID is offered.
    pub(super) fn mark_inherited_conditions(&mut self) {
        use Condition::*;
        for source in self.condition_sources.values_mut() {
            *source = Source::inherited();
        }
        for (field, present) in [
            (Intent, self.intent.is_some()),
            (Window, self.window.is_some()),
            (Comparison, self.comparison.is_some()),
            (Warehouse, self.filters.warehouse_scope().is_some()),
            (Product, self.filters.product_scope().is_some()),
            (Grouping, self.filters.inventory_grouping.is_some()),
            (Ranking, self.rank_by.is_some()),
            (Reference, self.filters.reference.is_some()),
            (PaymentStatement, self.filters.payment_statement.is_some()),
        ] {
            if present {
                self.mark(field, Source::inherited());
            }
        }
    }

    pub(super) fn mark_inventory_scope(&mut self, source: Source) {
        for field in [
            Condition::Warehouse,
            Condition::Product,
            Condition::Grouping,
        ] {
            self.condition_sources.entry(field).or_insert(source);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    #[test]
    fn current_evidence_filters_public_origins_and_hides_internal_run_ids() {
        let sources = ConditionSources::from([
            (Condition::Window, Source::inherited()),
            (Condition::Comparison, Source::Message),
            (
                Condition::Warehouse,
                Source::Inherited {
                    run_id: Some(Uuid::new_v4()),
                },
            ),
            (Condition::Ranking, Source::Message),
        ]);
        let mut answer = Answer::clarification(String::new());
        assert!(visible_sources(&sources, &answer).is_empty());
        answer
            .evidence
            .push(json!({"tool":"inventory_period_summary","period_role":"primary","window":{}}));
        assert_eq!(
            to_value(visible_sources(&sources, &answer)).unwrap(),
            json!({"window":"inherited","warehouse":"inherited"})
        );
    }
}
