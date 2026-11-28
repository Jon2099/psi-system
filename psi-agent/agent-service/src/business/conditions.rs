use super::{Answer, Filters, Input, Plan, Tool};
use psi_agent_framework::task::Origin;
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

pub(crate) fn pending_filter_sources(
    current: &Filters,
    pending: &Filters,
    run_id: Uuid,
) -> ConditionSources {
    [
        (
            Condition::Warehouse,
            warehouse_given(current),
            warehouse_given(pending),
        ),
        (
            Condition::Product,
            product_given(current),
            product_given(pending),
        ),
        (
            Condition::Grouping,
            current.inventory_grouping.is_some(),
            pending.inventory_grouping.is_some(),
        ),
    ]
    .into_iter()
    .filter(|&(_, explicit, prior)| !explicit && prior)
    .map(|(condition, _, _)| {
        (
            condition,
            Source::Inherited {
                run_id: Some(run_id),
            },
        )
    })
    .collect()
}

impl Plan {
    pub(super) fn mark(&mut self, condition: Condition, source: Source) {
        self.condition_sources.insert(condition, source);
    }

    pub(super) fn mark_input_filters(&mut self, input: &Input, prior: Option<&Plan>) {
        use Condition::*;
        let filter = &input.context;
        let inherited_inventory = prior.is_some_and(|plan| {
            plan.calls.iter().any(|call| {
                matches!(
                    call.tool,
                    Tool::InventoryPeriodSummary | Tool::InventoryEvidencePage
                )
            }) && self.intent.is_some_and(|intent| intent.inventory())
        });
        for (field, explicit, present) in [
            (
                Warehouse,
                warehouse_given(filter),
                warehouse_given(&self.filters) || inherited_inventory,
            ),
            (
                Product,
                product_given(filter),
                product_given(&self.filters) || inherited_inventory,
            ),
            (
                Grouping,
                filter.inventory_grouping.is_some(),
                self.filters.inventory_grouping.is_some() || inherited_inventory,
            ),
            (
                Reference,
                filter.reference.is_some(),
                self.filters.reference.is_some(),
            ),
            (
                PaymentStatement,
                filter.payment_statement.is_some(),
                self.filters.payment_statement.is_some(),
            ),
        ] {
            if explicit {
                self.mark(field, Source::Message);
            } else if prior.is_some() && present {
                self.mark(field, Source::inherited());
            }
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
            (Warehouse, warehouse_given(&self.filters)),
            (Product, product_given(&self.filters)),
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

    pub(super) fn mark_inventory_defaults(&mut self) {
        for field in [
            Condition::Warehouse,
            Condition::Product,
            Condition::Grouping,
        ] {
            self.condition_sources
                .entry(field)
                .or_insert(Source::Default);
        }
    }
}

fn warehouse_given(filters: &Filters) -> bool {
    !filters.warehouse_ids.is_empty() || filters.clear_warehouse_filter
}

fn product_given(filters: &Filters) -> bool {
    !filters.sku_ids.is_empty() || filters.clear_sku_filter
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
