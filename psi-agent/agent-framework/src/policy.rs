//! Compiles and applies scoped content rules to text and structured values.

use aho_corasick::AhoCorasick;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
};
use unicode_normalization::UnicodeNormalization;

pub const MAX_POLICY_BYTES: usize = 131_072;
pub const MAX_FIELD_BYTES: usize = 65_536;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Blocked,
    Encoding,
}

#[derive(Deserialize)]
#[serde(
    deny_unknown_fields,
    bound(deserialize = "Org: Deserialize<'de> + Ord")
)]
struct PolicyFile<Org> {
    version: i64,
    #[serde(default)]
    terms: Vec<RuleSpec>,
    #[serde(default)]
    organizations: BTreeMap<Org, Vec<RuleSpec>>,
    #[serde(default)]
    checks: Vec<Example<Org>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RuleSpec {
    Legacy(String),
    Explicit(RuleEntry),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleEntry {
    id: String,
    term: String,
    action: Action,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    #[default]
    Allow,
    Mask,
    Block,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "Org: Deserialize<'de>"))]
struct Example<Org> {
    #[serde(default)]
    org_id: Option<Org>,
    text: String,
    expect: Action,
}

struct Rule {
    id: String,
    action: Action,
}

struct Matcher {
    terms: AhoCorasick,
    rules: Vec<Rule>,
}

pub struct Rules<Org> {
    version: i64,
    global: Matcher,
    organizations: BTreeMap<Org, Matcher>,
}

pub struct Review<'a, Org> {
    rules: &'a Rules<Org>,
    org: Org,
}

fn normalized(text: &str) -> String {
    text.nfkc()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    *c,
                    '\u{ad}' | '\u{61c}' | '\u{180e}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
                )
        })
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

impl Matcher {
    fn compile(
        specs: Vec<RuleSpec>,
        ids: &mut BTreeSet<String>,
        legacy_prefix: &str,
    ) -> Option<Self> {
        let mut normalized_rules: BTreeMap<String, Rule> = BTreeMap::new();
        for (index, spec) in specs.into_iter().enumerate() {
            let (id, term, action) = match spec {
                RuleSpec::Legacy(term) => (format!("{legacy_prefix}-{index}"), term, Action::Block),
                RuleSpec::Explicit(rule) => (rule.id, rule.term, rule.action),
            };
            let pattern = normalized(&term);
            if id.is_empty()
                || id.len() > 64
                || !valid_rule_id(&id)
                || !ids.insert(id.clone())
                || pattern.is_empty()
                || pattern.chars().count() > 128
                || action == Action::Allow
            {
                return None;
            }
            let rule = normalized_rules.entry(pattern).or_insert_with(|| Rule {
                id: id.clone(),
                action,
            });
            if rule.action < action {
                *rule = Rule { id, action };
            }
        }
        let (patterns, rules): (Vec<_>, Vec<_>) = normalized_rules.into_iter().unzip();
        let terms = AhoCorasick::builder()
            .kind(Some(aho_corasick::AhoCorasickKind::ContiguousNFA))
            .build(patterns)
            .ok()?;
        Some(Self { terms, rules })
    }

    fn strongest(&self, text: &str) -> Option<&Rule> {
        let mut mask = None;
        for rule in self
            .terms
            .find_overlapping_iter(text)
            .map(|hit| &self.rules[hit.pattern().as_usize()])
        {
            if rule.action == Action::Block {
                return Some(rule);
            }
            mask = Some(rule);
        }
        mask
    }
}

fn valid_rule_id(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

impl<Org: Ord> Rules<Org> {
    pub fn version(&self) -> i64 {
        self.version
    }

    pub fn review(&self, org: Org) -> Review<'_, Org> {
        Review { rules: self, org }
    }

    pub fn compile(raw: &[u8]) -> Option<Self>
    where
        Org: DeserializeOwned + Display,
    {
        if raw.len() > MAX_POLICY_BYTES {
            return None;
        }
        let config = serde_json::from_slice::<PolicyFile<Org>>(raw).ok()?;
        let mut ids = BTreeSet::new();
        let rules = Self {
            version: config.version,
            global: Matcher::compile(config.terms, &mut ids, "legacy-global")?,
            organizations: config
                .organizations
                .into_iter()
                .enumerate()
                .map(|(index, (org, specs))| {
                    let key = org.to_string();
                    // Preserve existing UUID audit IDs. Opaque keys can include
                    // characters that are invalid in IDs, or be arbitrarily long.
                    let prefix = if !key.is_empty()
                        && key.len() <= 40
                        && key != "global"
                        && valid_rule_id(&key)
                    {
                        format!("legacy-{key}")
                    } else {
                        format!("legacy_org-{index}")
                    };
                    Some((org, Matcher::compile(specs, &mut ids, &prefix)?))
                })
                .collect::<Option<_>>()?,
        };
        if rules.version <= 0
            || config.checks.iter().any(|check| {
                rules
                    .action(check.org_id.as_ref(), &check.text)
                    .map(hit_action)
                    .ok()
                    != Some(check.expect)
            })
        {
            return None;
        }
        Some(rules)
    }

    fn action(&self, org: Option<&Org>, text: &str) -> Result<Option<&Rule>, Error> {
        if text.len() > MAX_FIELD_BYTES {
            return Err(Error::Blocked);
        }
        let text = normalized(text);
        if text.len() > MAX_FIELD_BYTES {
            return Err(Error::Blocked);
        }
        let global = self.global.strongest(&text);
        if global.is_some_and(|rule| rule.action == Action::Block) {
            return Ok(global);
        }
        Ok(org
            .and_then(|org| self.organizations.get(org))
            .and_then(|matcher| matcher.strongest(&text))
            .or(global))
    }
}

fn hit_action(hit: Option<&Rule>) -> Action {
    hit.map_or(Action::Allow, |rule| rule.action)
}

impl<Org: Ord> Review<'_, Org> {
    fn action(&self, text: &str, on_match: &dyn Fn(&str, Action)) -> Result<Action, Error> {
        let hit = self.rules.action(Some(&self.org), text)?;
        if let Some(rule) = hit {
            on_match(&rule.id, rule.action);
        }
        Ok(hit_action(hit))
    }

    pub fn check(&self, text: &str, on_match: &dyn Fn(&str, Action)) -> Result<(), Error> {
        if self.action(text, on_match)? == Action::Allow {
            Ok(())
        } else {
            Err(Error::Blocked)
        }
    }

    pub fn masked_text(&self, text: &str, on_match: &dyn Fn(&str, Action)) -> Result<bool, Error> {
        match self.action(text, on_match)? {
            Action::Allow => Ok(false),
            Action::Mask => Ok(true),
            Action::Block => Err(Error::Blocked),
        }
    }

    pub fn masked(
        &self,
        value: &impl Serialize,
        on_match: &dyn Fn(&str, Action),
    ) -> Result<bool, Error> {
        self.masked_value(
            &serde_json::to_value(value).map_err(|_| Error::Encoding)?,
            on_match,
        )
    }

    pub fn value(
        &self,
        value: &impl Serialize,
        on_match: &dyn Fn(&str, Action),
    ) -> Result<(), Error> {
        if self.masked(value, on_match)? {
            Err(Error::Blocked)
        } else {
            Ok(())
        }
    }

    pub fn masked_value(
        &self,
        value: &Value,
        on_match: &dyn Fn(&str, Action),
    ) -> Result<bool, Error> {
        match value {
            Value::String(text) => self.masked_text(text, on_match),
            Value::Number(number) => self.masked_text(&number.to_string(), on_match),
            Value::Array(items) => items.iter().try_fold(false, |masked, value| {
                Ok(self.masked_value(value, on_match)? | masked)
            }),
            Value::Object(items) => items.values().try_fold(false, |masked, value| {
                Ok(self.masked_value(value, on_match)? | masked)
            }),
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_invisible_formatting_in_policy_matching() {
        let rules = Rules::<String>::compile(br#"{"version":1,"terms":["test marker"]}"#).unwrap();
        let check = rules.review("test".into());
        let on_match = |_: &str, _: Action| {};
        for formatting in ['\u{ad}', '\u{61c}', '\u{180e}', '\u{202d}', '\u{2067}'] {
            let decorated = format!("test{formatting}marker");
            assert_eq!(check.check(&decorated, &on_match), Err(Error::Blocked));
        }
        assert_eq!(check.check("test maker", &on_match), Ok(()));
    }

    #[test]
    fn rules_for_an_opaque_organization_stay_scoped() {
        let rules = Rules::<String>::compile(
            br#"{
            "version": 1,
            "terms": ["global restriction"],
            "organizations": {"customer/eu:42": ["local restriction"]},
            "checks": [
                {"org_id":"customer/eu:42","text":"LOCAL RESTRICTION","expect":"block"},
                {"org_id":"other","text":"LOCAL RESTRICTION","expect":"allow"}
            ]
        }"#,
        )
        .unwrap();
        let ignore = |_: &str, _: Action| {};
        assert_eq!(
            rules
                .review("customer/eu:42".into())
                .check("local restriction", &ignore),
            Err(Error::Blocked)
        );
        assert_eq!(
            rules
                .review("other".into())
                .check("local restriction", &ignore),
            Ok(())
        );
        assert_eq!(
            rules
                .review("other".into())
                .check("global restriction", &ignore),
            Err(Error::Blocked)
        );
    }
}
