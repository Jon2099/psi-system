use crate::{
    business::{Answer, Evidence, Fact},
    error::Error,
};
use psi_agent_framework::policy::{Action, Error as RuleError, MAX_POLICY_BYTES};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::SystemTime,
};
use uuid::Uuid;

type Rules = psi_agent_framework::policy::Rules<Uuid>;

#[derive(Clone)]
pub struct Policy {
    path: PathBuf,
    active: Arc<RwLock<Active>>,
}

#[derive(Default)]
struct Active {
    observed: Option<(SystemTime, u64)>,
    rules: Option<Arc<Rules>>,
}

pub struct Review {
    rules: Arc<Rules>,
    org: Uuid,
    run: Option<Uuid>,
    phase: &'static str,
}

/// Verified source material retained for reprojection if policy changes during delivery.
pub(crate) struct AnswerSource {
    pub facts: Vec<Fact>,
    pub evidence: Vec<Evidence>,
    pub missing: Vec<String>,
}

impl AnswerSource {
    pub fn project(&self, review: &Review) -> Result<(Answer, Vec<Evidence>), Error> {
        let mut evidence = self.evidence.clone();
        let answer = review.completed(self.facts.clone(), &mut evidence, self.missing.clone())?;
        Ok((answer, evidence))
    }
}

impl Policy {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            path: crate::setting("AGENT_CONTENT_POLICY")?.into(),
            active: Arc::new(RwLock::new(Active::default())),
        })
    }

    fn update(&self) {
        let Ok(metadata) = self.path.metadata() else {
            return;
        };
        let Ok(modified) = metadata.modified() else {
            return;
        };
        let observed = (modified, metadata.len());
        if self.active.read().unwrap().observed == Some(observed) {
            return;
        }
        let mut active = self.active.write().unwrap();
        if active.observed == Some(observed) {
            return;
        }
        let result = (|| {
            let mut raw = Vec::new();
            File::open(&self.path)
                .ok()?
                .take((MAX_POLICY_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .ok()?;
            let rules = Rules::compile(&raw)?;
            if active
                .rules
                .as_ref()
                .is_some_and(|old| old.version() >= rules.version())
            {
                return None;
            }
            Some(rules)
        })();
        active.observed = Some(observed);
        if let Some(rules) = result {
            tracing::info!(
                policy_version = rules.version(),
                "agent content policy applied"
            );
            active.rules = Some(Arc::new(rules));
        } else {
            tracing::warn!("agent content policy publication rejected");
        }
    }

    fn rules(&self) -> Result<Arc<Rules>, Error> {
        self.update();
        self.active
            .read()
            .unwrap()
            .rules
            .clone()
            .ok_or(Error::PolicyUnavailable)
    }

    pub fn revision(&self) -> Result<i64, Error> {
        Ok(self.rules()?.version())
    }

    pub fn review(
        &self,
        org: Uuid,
        run: Option<Uuid>,
        phase: &'static str,
    ) -> Result<Review, Error> {
        Ok(Review {
            rules: self.rules()?,
            org,
            run,
            phase,
        })
    }

    pub fn ensure_current(&self, review: &Review) -> Result<(), Error> {
        if self.revision()? == review.version() {
            Ok(())
        } else {
            Err(Error::PolicyUnavailable)
        }
    }
}

impl Review {
    pub fn for_run(&self, run: Uuid) -> Self {
        Self {
            rules: self.rules.clone(),
            run: Some(run),
            org: self.org,
            phase: self.phase,
        }
    }

    pub fn version(&self) -> i64 {
        self.rules.version()
    }

    fn log_match(&self, id: &str, action: Action) {
        tracing::info!(
            org_id=%self.org, run_id=?self.run, policy_version=self.version(),
            rule_id=%id, phase=self.phase, ?action, "agent content policy match"
        );
    }

    fn evaluate<T>(
        &self,
        check: impl FnOnce(
            psi_agent_framework::policy::Review<'_, Uuid>,
            &dyn Fn(&str, Action),
        ) -> Result<T, RuleError>,
    ) -> Result<T, Error> {
        check(self.rules.review(self.org), &|id, action| {
            self.log_match(id, action)
        })
        .map_err(|error| match error {
            RuleError::Blocked => Error::Blocked,
            RuleError::Encoding => Error::Unavailable,
        })
    }

    pub fn check(&self, text: &str) -> Result<(), Error> {
        self.evaluate(|review, log| review.check(text, log))
    }

    pub fn masked_text(&self, text: &str) -> Result<bool, Error> {
        self.evaluate(|review, log| review.masked_text(text, log))
    }

    pub fn allows_explanation(&self, text: &str) -> Result<bool, Error> {
        match self.masked_text(text) {
            Ok(masked) => Ok(!masked),
            Err(Error::Blocked) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn masked(&self, value: &impl Serialize) -> Result<bool, Error> {
        self.evaluate(|review, log| review.masked(value, log))
    }

    pub fn value(&self, value: &impl Serialize) -> Result<(), Error> {
        self.evaluate(|review, log| review.value(value, log))
    }

    pub fn masked_value(&self, value: &Value) -> Result<bool, Error> {
        self.evaluate(|review, log| review.masked_value(value, log))
    }

    pub fn clarification(&self, mut answer: Answer) -> Result<Answer, Error> {
        self.check(&answer.text)?;
        let offered = answer.candidates.len()
            + answer.time_choices.len()
            + answer.metric_choices.len()
            + answer.history_choices.len();
        let mut candidates = Vec::new();
        for candidate in std::mem::take(&mut answer.candidates) {
            if !self.masked(&candidate)? {
                candidates.push(candidate);
            }
        }
        answer.candidates = candidates;
        let mut choices = Vec::new();
        for choice in std::mem::take(&mut answer.time_choices) {
            if !self.masked(&choice)? {
                choices.push(choice);
            }
        }
        answer.time_choices = choices;
        let mut history = Vec::new();
        for choice in std::mem::take(&mut answer.history_choices) {
            if !self.masked(&choice)? {
                history.push(choice);
            }
        }
        answer.history_choices = history;
        for choice in std::mem::take(&mut answer.metric_choices) {
            if !self.masked_text(&choice)? {
                answer.metric_choices.push(choice);
            }
        }
        if let Some(window) = &answer.metric_window
            && self.masked(window)?
        {
            answer.metric_window = None;
        }
        let visible = answer.candidates.len()
            + answer.time_choices.len()
            + answer.metric_choices.len()
            + answer.history_choices.len();
        if visible < offered {
            answer.missing.push("部分选项按当前策略隐藏。".into());
            if visible == 0 {
                answer.text = "可选项已隐藏，请重新描述查询条件。".into();
            }
        }
        self.value(&answer)?;
        Ok(answer)
    }

    pub fn evidence_masked(&self, evidence: &Evidence) -> Result<bool, Error> {
        Ok(self.masked(&evidence.public())? | self.masked(&evidence.call.args)?)
    }

    pub fn evidence_rows(&self, rows: Vec<Value>) -> Result<(Vec<Value>, bool), Error> {
        let mut visible = Vec::with_capacity(rows.len());
        let mut restricted = false;
        for row in rows {
            let mut item = row.as_object().ok_or(Error::Unavailable)?.clone();
            for key in [
                "doc_no",
                "internal_no",
                "serial_no",
                "loss_reason_code",
                "base_unit",
            ] {
                if let Some(value) = item.get(key)
                    && self.masked_value(value)?
                {
                    item.remove(key);
                    restricted = true;
                }
            }
            let item = Value::Object(item);
            if self.masked_value(&item)? {
                restricted = true;
            } else {
                visible.push(item);
            }
        }
        Ok((visible, restricted))
    }

    pub fn facts(
        &self,
        facts: &[Fact],
        hidden: &mut BTreeSet<Uuid>,
    ) -> Result<Vec<Option<Fact>>, Error> {
        let unavailable = hidden.clone();
        let mut projected = Vec::with_capacity(facts.len());
        for fact in facts {
            let mut item = fact.clone();
            if let Some(unit) = item.unit.as_deref()
                && self.masked_text(unit)?
            {
                item.unit = None;
            }
            if self.masked(&item)? || unavailable.contains(&item.evidence_id) {
                hidden.insert(item.evidence_id);
                projected.push(None);
            } else {
                projected.push(Some(item));
            }
        }
        loop {
            let mut removed = false;
            for fact in &mut projected {
                if fact
                    .as_ref()
                    .is_some_and(|item| item.dependencies.iter().any(|id| hidden.contains(id)))
                {
                    hidden.insert(fact.take().expect("checked fact").evidence_id);
                    removed = true;
                }
            }
            if !removed {
                return Ok(projected);
            }
        }
    }

    pub fn completed(
        &self,
        facts: Vec<Fact>,
        evidence: &mut Vec<Evidence>,
        missing: Vec<String>,
    ) -> Result<Answer, Error> {
        let mut hidden = BTreeSet::new();
        let mut restricted = false;
        let mut items = Vec::with_capacity(evidence.len());
        for mut item in std::mem::take(evidence) {
            if self.evidence_masked(&item)? {
                hidden.insert(item.id);
                restricted = true;
            } else {
                if let Some(target) = item.target.as_ref()
                    && self.masked(target)?
                {
                    item.target = None;
                    restricted = true;
                }
                items.push(item);
            }
        }
        let mut projected: Vec<_> = self
            .facts(&facts, &mut hidden)?
            .into_iter()
            .flatten()
            .collect();
        let kept: BTreeSet<_> = projected.iter().map(|fact| fact.evidence_id).collect();
        items.retain(|item| !hidden.contains(&item.id) || kept.contains(&item.id));
        let visible: BTreeSet<_> = items.iter().map(|item| item.id).collect();
        projected.retain(|fact| visible.contains(&fact.evidence_id));
        *evidence = items;

        let mut gaps = Vec::with_capacity(missing.len());
        restricted |= projected.len() != facts.len();
        for gap in missing {
            if self.masked_text(&gap)? {
                restricted = true;
            } else {
                gaps.push(gap);
            }
        }
        if restricted {
            gaps.push("部分内容按当前策略隐藏。".into());
        }
        let answer = Answer::render(projected, evidence, gaps);
        self.value(&answer)?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::business::{Call, Candidate, Filters, Tool};
    use psi_agent_framework::policy::MAX_FIELD_BYTES;
    use serde_json::json;

    fn review(config: &Value, org: Uuid) -> Review {
        Review {
            rules: Arc::new(Rules::compile(&serde_json::to_vec(config).unwrap()).unwrap()),
            org,
            run: None,
            phase: "test",
        }
    }

    #[test]
    fn overlap_checks_the_strongest_normalized_rule_within_the_tenant() {
        let org = Uuid::new_v4();
        let local = review(
            &json!({
                "version": 1,
                "terms": ["历史禁用", {"id":"mask-demo","term":"演示","action":"mask"}],
                "organizations": {org.to_string(): [
                    {"id":"block-demo-a","term":"演示Ａ","action":"block"},
                    {"id":"mask-same","term":"独立Ｃ","action":"mask"},
                    {"id":"block-same","term":"独立c","action":"block"}
                ]},
                "checks": [
                    {"text":"项目演示","expect":"mask"},
                    {"org_id":org,"text":"演示 a","expect":"block"},
                    {"text":"上周退款和库存成本是多少","expect":"allow"}
                ]
            }),
            org,
        );
        assert!(matches!(local.masked_text("项目演示"), Ok(true)));
        assert!(matches!(
            local.masked_text("项目演示\n\u{200b}Ａ"),
            Err(Error::Blocked)
        ));
        assert!(matches!(local.masked_text("独立Ｃ"), Err(Error::Blocked)));
        assert!(matches!(local.masked_text("历史禁用"), Err(Error::Blocked)));
        assert!(matches!(
            local.masked_text(&"x".repeat(MAX_FIELD_BYTES + 1)),
            Err(Error::Blocked)
        ));
        let other = Review {
            org: Uuid::new_v4(),
            ..local
        };
        assert!(matches!(other.masked_text("项目演示A"), Ok(true)));
        assert!(other.check("上周退款和库存成本是多少").is_ok());
    }

    #[test]
    fn projection_preserves_optional_fields_and_removes_affected_facts_and_links() {
        let review = review(
            &json!({
                "version": 1,
                "terms": [
                    {"id":"mask-unit", "term":"整箱", "action":"mask"},
                    {"id":"mask-value", "term":"168.42", "action":"mask"},
                    {"id":"mask-note", "term":"保密票号", "action":"mask"},
                    {"id":"block-assembled", "term":"合计:99", "action":"block"}
                ]
            }),
            Uuid::new_v4(),
        );
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let fact = |id, label: &str, value: &str, dependencies| Fact {
            label: label.into(),
            value: value.into(),
            unit: Some("整箱".into()),
            evidence_id: id,
            dependencies,
            cost: false,
        };
        let evidence = |id| Evidence {
            id,
            call: Call {
                tool: Tool::InventoryPeriodSummary,
                args: json!({}),
            },
            read_at: chrono::Utc::now(),
            source_watermark: None,
            snapshot: None,
            window: None,
            cutoff: None,
            period_role: None,
            warehouses: vec![],
            warehouse_scope: None,
            warehouse_labels: Vec::new(),
            target: None,
            consistency: None,
            has_more_finance_rows: None,
        };
        let original = AnswerSource {
            facts: vec![
                fact(a, "数量", "37", vec![]),
                fact(b, "成本", "168.42", vec![]),
                fact(c, "总额", "可核对", vec![b]),
            ],
            evidence: vec![evidence(a), evidence(b), evidence(c)],
            missing: vec![],
        };
        let newer = self::review(
            &json!({"version":2, "terms":[{"id":"mask-label","term":"数量","action":"mask"}]}),
            review.org,
        );
        let (answer, mut evidence_set) = original.project(&review).unwrap();
        assert_eq!(
            evidence_set.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![a]
        );
        assert_eq!(answer.facts.len(), 1);
        assert_eq!(answer.facts[0].value, "37");
        assert!(answer.facts[0].unit.is_none());
        assert!(!answer.text.contains("168.42"));
        let (reprojected, sources) = original.project(&newer).unwrap();
        assert_eq!(
            sources.iter().map(|item| item.id).collect::<Vec<_>>(),
            [b, c]
        );
        assert!(!reprojected.facts.iter().any(|fact| fact.value == "37"));
        assert!(reprojected.facts.iter().any(|fact| fact.value == "168.42"));
        let mut hidden = BTreeSet::from([a]);
        let kept = review
            .facts(
                &[
                    fact(a, "数量", "37", vec![]),
                    fact(b, "可见数量", "18", vec![]),
                ],
                &mut hidden,
            )
            .unwrap();
        assert!(kept[0].is_none());
        assert!(kept[1].is_some());
        assert!(matches!(
            review.completed(
                vec![fact(a, "合计", "99", vec![])],
                &mut evidence_set,
                vec![]
            ),
            Err(Error::Blocked)
        ));
        let (rows, restricted) = review
            .evidence_rows(vec![
                json!({"doc_no":"保密票号123","entry_id":"row1","delta_qty":37}),
                json!({"doc_no":"公开","entry_id":"row2","delta_value_minor":168.42}),
            ])
            .unwrap();
        assert!(restricted);
        assert_eq!(rows, vec![json!({"entry_id":"row1","delta_qty":37})]);
        let mut choice = Answer::clarification("请选定查询对象。".into());
        choice.candidates.push(Candidate {
            label: "保密票号".into(),
            text: "请查询这张票据".into(),
            context: Filters::default(),
            specification: None,
            code: None,
        });
        let choice = review.clarification(choice).unwrap();
        assert!(choice.candidates.is_empty());
        assert_eq!(choice.text, "可选项已隐藏，请重新描述查询条件。");
    }

    #[test]
    fn invalid_publication_keeps_the_last_valid_revision_and_checks_new_examples() {
        let dir = std::env::temp_dir().join(format!("psi-policy-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let policy = Policy {
            path: dir.join("rules.json"),
            active: Arc::new(RwLock::new(Active::default())),
        };
        let publish = |contents: &str| {
            let temporary = dir.join("new.json");
            std::fs::write(&temporary, contents).unwrap();
            std::fs::rename(temporary, &policy.path).unwrap();
        };
        assert!(matches!(policy.revision(), Err(Error::PolicyUnavailable)));
        publish(r#"{"version":1,"terms":[]}"#);
        assert_eq!(policy.revision().unwrap(), 1);
        publish(r#"{"version":2,"terms":[],"checks":[{"text":"正常","expect":"block"}]}"#);
        assert_eq!(policy.revision().unwrap(), 1);
        publish(r#"{"version":3,"terms":["下一版"]}"#);
        assert_eq!(policy.revision().unwrap(), 3);
        assert!(matches!(
            policy
                .review(Uuid::new_v4(), None, "test")
                .unwrap()
                .check("下一版"),
            Err(Error::Blocked)
        ));
        publish(r#"{"version":2,"terms":["版本回滚"]}"#);
        assert_eq!(policy.revision().unwrap(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
