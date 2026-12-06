use crate::{
    business::{self, Evidence, Fact, Tool},
    error::Error,
    policy::Review,
};
use serde_json::Value;
use std::future::Future;
use uuid::Uuid;

#[derive(Clone)]
pub(crate) enum Access {
    Full { cost: bool },
    InstructionLedger(Vec<Fact>),
}

impl Access {
    pub(crate) fn permits_fact(&self, fact: &Fact) -> bool {
        match self {
            Self::Full { cost } => *cost || !fact.cost,
            Self::InstructionLedger(current) => {
                business::is_instruction_ledger_fact(fact)
                    && current.iter().any(|observed| {
                        fact.label == observed.label
                            && fact.value == observed.value
                            && fact.unit == observed.unit
                    })
            }
        }
    }

    pub(crate) fn permits_dependency(&self, needs_cost: bool) -> bool {
        matches!(self, Self::Full { cost } if *cost || !needs_cost)
    }
}

pub(crate) fn check_request(review: &Review, item: &Evidence, args: &Value) -> Result<(), Error> {
    if review.evidence_masked(item)? {
        return Err(Error::Hidden);
    }
    review.value(args)
}

fn access(item: &Evidence, data: &Value, org: Uuid) -> Result<Access, Error> {
    match item.current_cost(data, org) {
        Ok(cost) => Ok(Access::Full { cost }),
        Err(Error::Hidden) if item.call.tool == Tool::FinanceInstructionStatus => {
            let payload = data.get("data").unwrap_or(data);
            if payload["channel"]["coverage"] != "partial"
                || payload["channel"]["missing"] != "restricted"
            {
                return Err(Error::Hidden);
            }
            let (_, mut facts, _) = business::check_result(&item.call, data, None, org, None)?;
            facts.retain(business::is_instruction_ledger_fact);
            Ok(Access::InstructionLedger(facts))
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn recheck<F>(
    review: &Review,
    item: &Evidence,
    args: Value,
    org: Uuid,
    fetch: impl FnOnce(Value) -> F,
) -> Result<(Value, Access), Error>
where
    F: Future<Output = Result<Value, Error>>,
{
    check_request(review, item, &args)?;
    let data = fetch(args).await?;
    review.masked_value(&data)?;
    let visibility = access(item, &data, org)?;
    Ok((data, visibility))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::business::Call;
    use serde_json::json;

    #[test]
    fn restricted_instruction_retains_only_verified_ledger_facts() {
        let org = Uuid::now_v7();
        let id = Uuid::now_v7();
        let call = Call {
            tool: Tool::FinanceInstructionStatus,
            args: json!({"instruction_id":id}),
        };
        let mut receipt = json!({"source":"finance-server","coverage":"complete",
            "read_at":"2026-12-06T01:00:00Z",
            "data":{"instruction_id":id,"currency":"CNY","status":"succeeded",
                "amount_minor":"3000","applied_minor":"2000",
                "channel":{"coverage":"complete","simulated":false,"status":"succeeded"}}});
        let (item, original, _) = business::check_result(&call, &receipt, None, org, None).unwrap();
        assert!(
            access(&item, &receipt, org)
                .unwrap()
                .permits_dependency(true)
        );
        receipt["data"]["channel"] = json!({"coverage":"partial","missing":"restricted"});
        let restricted = access(&item, &receipt, org).unwrap();
        assert!(!restricted.permits_dependency(false));
        let labels: Vec<_> = original
            .iter()
            .filter(|fact| restricted.permits_fact(fact))
            .map(|fact| fact.label.as_str())
            .collect();
        assert_eq!(labels, ["财务资金指令状态", "指令金额", "账面已核销"]);
        receipt["data"]["amount_minor"] = json!("4000");
        let changed = access(&item, &receipt, org).unwrap();
        assert!(
            !changed.permits_fact(
                original
                    .iter()
                    .find(|fact| fact.label == "指令金额")
                    .unwrap()
            )
        );
        receipt["data"]["channel"]["missing"] = json!("source_unavailable");
        assert!(matches!(access(&item, &receipt, org), Err(Error::Hidden)));
    }

    #[test]
    fn a_cost_revocation_blocks_cost_facts_and_derived_costs() {
        let fact = Fact {
            label: "数量".into(),
            value: "2".into(),
            unit: None,
            evidence_id: Uuid::now_v7(),
            dependencies: vec![],
            cost: false,
        };
        let access = Access::Full { cost: false };
        assert!(access.permits_fact(&fact) && access.permits_dependency(false));
        assert!(!access.permits_fact(&Fact { cost: true, ..fact }));
        assert!(!access.permits_dependency(true));
    }
}
