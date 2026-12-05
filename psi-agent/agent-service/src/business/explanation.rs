use super::{Answer, Fact};
use crate::auth::fingerprint;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub(crate) struct Request<'a> {
    question: &'a str,
    coverage: &'a str,
    missing: &'a [String],
    facts: Vec<SourceFact<'a>>,
}

#[derive(Serialize)]
struct SourceFact<'a> {
    id: usize,
    label: &'a str,
    value: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    unit: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Draft {
    text: String,
    fact_ids: Vec<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Explanation {
    pub text: String,
    // Any fact sent to the model can affect its reply, including uncited facts.
    input_facts: Vec<String>,
    coverage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    missing: Option<Vec<String>>,
}

impl<'a> Request<'a> {
    pub fn new(question: &'a str, answer: &'a Answer) -> Self {
        Self {
            question,
            coverage: &answer.coverage,
            missing: &answer.missing,
            facts: answer
                .facts
                .iter()
                .enumerate()
                .map(|(index, fact)| SourceFact {
                    id: index + 1,
                    label: &fact.label,
                    value: &fact.value,
                    unit: fact.unit.as_deref(),
                })
                .collect(),
        }
    }

    pub fn validate(&self, draft: Draft) -> Option<String> {
        let text = draft.text.trim();
        if text.is_empty()
            || text.chars().count() > 480
            || text.chars().any(|ch| ch.is_control() && ch != '\n')
            || draft.fact_ids.is_empty()
            || !draft
                .fact_ids
                .iter()
                .all(|id| (1..=self.facts.len()).contains(id))
        {
            return None;
        }
        Some(text.to_owned())
    }
}

impl Explanation {
    pub fn new(text: String, answer: &Answer) -> Self {
        Self {
            text,
            input_facts: fact_keys(&answer.facts),
            coverage: answer.coverage.clone(),
            missing: Some(answer.missing.clone()),
        }
    }

    pub fn matches(&self, answer: &Answer) -> bool {
        !answer.has_verified_time_scope()
            && !self.input_facts.is_empty()
            && self.coverage == answer.coverage
            && self
                .missing
                .as_ref()
                .is_none_or(|missing| *missing == answer.missing)
            && self.input_facts == fact_keys(&answer.facts)
    }
}

fn fact_keys(facts: &[Fact]) -> Vec<String> {
    let mut keys: Vec<_> = facts
        .iter()
        .map(|fact| fingerprint(serde_json::to_vec(fact).expect("serializable fact")))
        .collect();
    keys.sort_unstable();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn validates_explanation_and_hides_it_if_any_input_fact_changes() {
        let mut answer = Answer::render(vec![], &[], vec![]);
        for (label, value) in [
            ("召回单 QA-1", "抽查发现标签有误"),
            ("召回单 QA-2", "复查发现标注不清"),
        ] {
            answer.facts.push(Fact {
                label: label.into(),
                value: value.into(),
                unit: None,
                evidence_id: Uuid::new_v4(),
                cost: false,
                dependencies: vec![],
            });
        }
        answer.missing.push("细项暂无记录".into());
        let request = Request::new("有没有更具体的原因？", &answer);
        assert_eq!(request.missing, ["细项暂无记录"]);
        for ids in [json!([]), json!([0]), json!([1, 3])] {
            let draft =
                serde_json::from_value(json!({"text":"未登记哪一项标签有误。", "fact_ids":ids}))
                    .unwrap();
            assert!(request.validate(draft).is_none());
        }
        let draft =
            serde_json::from_value(json!({"text":" 单据未登记哪一项标签有误。 ","fact_ids":[1]}))
                .unwrap();
        let explanation = Explanation::new(request.validate(draft).unwrap(), &answer);
        assert_eq!(explanation.text, "单据未登记哪一项标签有误。");
        answer.facts.reverse();
        assert!(explanation.matches(&answer));
        answer
            .evidence
            .push(json!({"window":{"expression":"昨天"}}));
        assert!(answer.has_verified_time_scope());
        assert!(!explanation.matches(&answer));
        answer.evidence.clear();
        let gap = answer.missing.pop().unwrap();
        assert!(!explanation.matches(&answer));
        answer.missing.push(gap);
        answer.coverage = "partial".into();
        assert!(!explanation.matches(&answer));
        answer.coverage = "complete".into();
        answer.facts.remove(0);
        assert!(!explanation.matches(&answer));
    }
}
