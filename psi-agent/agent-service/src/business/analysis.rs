use super::{Call, Intent, Plan, Tool, format_yuan};
use crate::error::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Sum,
    Count,
    Min,
    Max,
    Detail,
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    operation: Operation,
    metric: Option<String>,
    #[serde(default)]
    include_record: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Analysis {
    metric: String,
    operation: Operation,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    include_record: bool,
}

#[derive(Deserialize)]
struct Metric {
    label: String,
    intent: Intent,
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    OpenItems {
        field: String,
        book: String,
        direction: String,
        outstanding: Option<bool>,
    },
    Inventory {
        field: String,
    },
}

impl Source {
    fn tool(&self) -> Tool {
        match self {
            Self::OpenItems { .. } => Tool::FinanceOpenItems,
            Self::Inventory { .. } => Tool::InventoryPeriodSummary,
        }
    }

    fn operations(&self) -> &'static [Operation] {
        use Operation::*;
        match self {
            Self::OpenItems { .. } => &[Sum, Count, Min, Max],
            Self::Inventory { .. } => &[Sum, Min, Max],
        }
    }
}

static METRICS: LazyLock<BTreeMap<String, Metric>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../config/analysis-metrics.json"))
        .expect("checked analysis metric definitions")
});

pub(crate) fn catalog(scopes: &[String]) -> Value {
    let available: BTreeMap<_, _> = METRICS
        .iter()
        .filter(|(_, metric)| metric.source.tool().delegated_scopes(scopes).is_some())
        .map(|(id, metric)| {
            (
                id,
                json!([metric.label, metric.intent, metric.source.operations()]),
            )
        })
        .collect();
    json!(available)
}

pub(crate) fn apply(
    plan: &mut Plan,
    request: Option<&Request>,
    prior: Option<&Plan>,
    scopes: &[String],
) {
    let prior = prior.filter(|previous| plan.uses_previous && previous.intent == plan.intent);
    let previous = prior.and_then(|previous| previous.analysis.as_ref());
    let analysis = match request {
        Some(request) if request.operation == Operation::Unsupported => {
            plan.clarification("当前业务范围无法执行这项统计。请明确要统计的指标和范围。");
            return;
        }
        Some(request) => {
            let metric = request
                .metric
                .as_ref()
                .or_else(|| previous.map(|a| &a.metric));
            let Some(metric) = metric else {
                if request.operation == Operation::Detail {
                    return;
                }
                plan.clarification("请指定要统计的业务指标，例如未核销应付款或期末库存成本。");
                return;
            };
            Analysis {
                metric: metric.clone(),
                operation: request.operation,
                include_record: request.include_record
                    && matches!(request.operation, Operation::Min | Operation::Max),
            }
        }
        None => {
            let Some(previous) = previous else { return };
            previous.clone()
        }
    };
    let Some(metric) = METRICS.get(&analysis.metric).filter(|metric| {
        (plan.intent == Some(metric.intent)
            || plan.intent == Some(Intent::InventoryAndLoss) && metric.intent.inventory())
            && (analysis.operation == Operation::Detail
                || metric.source.operations().contains(&analysis.operation))
            && (!analysis.include_record || matches!(metric.source, Source::OpenItems { .. }))
            && metric.source.tool().delegated_scopes(scopes).is_some()
    }) else {
        plan.clarification("当前业务范围无法执行这项统计。请明确要统计的指标或改查明细。");
        return;
    };
    if let Source::OpenItems {
        field,
        book,
        direction,
        outstanding,
    } = &metric.source
    {
        for call in plan
            .calls
            .iter_mut()
            .filter(|call| call.tool == metric.source.tool())
        {
            let args = call.args.as_object_mut().expect("planned tool arguments");
            args.insert("book".into(), json!(book));
            args.insert("direction".into(), json!(direction));
            if let Some(outstanding) = outstanding
                && prior.is_none()
            {
                args.insert("outstanding".into(), json!(outstanding));
            }
            if analysis.operation == Operation::Detail {
                args.remove("aggregate");
            } else {
                args.remove("limit");
                let mut aggregate = json!({"operation":analysis.operation,"field":field});
                if analysis.include_record {
                    aggregate["include_record"] = json!(true);
                }
                args.insert("aggregate".into(), aggregate);
            }
        }
    } else if analysis.operation != Operation::Detail {
        plan.rank_by = None;
    }
    plan.analysis = (analysis.operation != Operation::Detail).then_some(analysis);
}

fn minor(value: &Value) -> Result<i128, Error> {
    value
        .as_str()
        .and_then(|value| value.parse().ok())
        .ok_or(Error::Unavailable)
}

pub(crate) fn finance_fact(
    call: &Call,
    payload: &Value,
) -> Result<(String, Value, Option<&'static str>), Error> {
    let aggregate = &call.args["aggregate"];
    let operation: Operation =
        serde_json::from_value(aggregate["operation"].clone()).map_err(|_| Error::Unavailable)?;
    let metric = METRICS
        .values()
        .find(|metric| match &metric.source {
            Source::OpenItems {
                field,
                book,
                direction,
                outstanding,
            } => {
                aggregate["field"] == field.as_str()
                    && call.args["book"] == book.as_str()
                    && call.args["direction"] == direction.as_str()
                    && outstanding.is_none_or(|value| call.args["outstanding"] == value)
            }
            Source::Inventory { .. } => false,
        })
        .ok_or(Error::Unavailable)?;
    let row = &payload["summary"];
    let count = row["item_count"].as_u64().ok_or(Error::Unavailable)?;
    if payload["scope"] != call.args
        || !payload["next_cursor"].is_null()
        || payload.get("items").is_some()
        || row["currency"] != "CNY"
        || call.args["as_of"].is_null() && payload["mode"] != "realtime"
    {
        return Err(Error::Unavailable);
    }
    let value = match operation {
        Operation::Count if row["value"] == count.to_string() => json!(count),
        Operation::Sum if count == 0 && row["value"] == "0" => json!("0.00"),
        Operation::Min | Operation::Max if count == 0 && row["value"].is_null() => {
            json!("无匹配记录")
        }
        Operation::Sum | Operation::Min | Operation::Max if count > 0 => {
            let amount = minor(&row["value"])?;
            if amount < 0
                || aggregate["field"] == "unapplied_minor"
                    && call.args["outstanding"] == true
                    && amount == 0
            {
                return Err(Error::Unavailable);
            }
            json!(format_yuan(amount))
        }
        _ => return Err(Error::Unavailable),
    };
    let unit = if operation == Operation::Count {
        Some("笔")
    } else if row["value"].is_null() {
        None
    } else {
        Some("元")
    };
    Ok((label(metric, operation), value, unit))
}

pub(crate) fn finance_extreme_facts(
    call: &Call,
    payload: &Value,
) -> Result<Vec<(String, Value)>, Error> {
    if call.args["aggregate"]["include_record"] != true {
        return Ok(vec![]);
    }
    let summary = &payload["summary"];
    let count = summary["item_count"].as_u64().ok_or(Error::Unavailable)?;
    let record = summary.get("record").ok_or(Error::Unavailable)?;
    if count == 0 && record.is_null() {
        return Ok(vec![]);
    }
    let tied = record["tied_count"]
        .as_u64()
        .filter(|tied| (1..=count).contains(tied))
        .ok_or(Error::Unavailable)?;
    let uuid = |field: &str| {
        record[field]
            .as_str()
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .ok_or(Error::Unavailable)
    };
    if !super::finance_open_row_matches(call, record)
        || record["currency"] != summary["currency"]
        || record["value"] != summary["value"]
        || call.args["aggregate"]["field"] == "unapplied_minor"
            && record["unapplied_minor"] != summary["value"]
    {
        return Err(Error::Unavailable);
    }
    let mut facts = vec![
        ("往来项目编号".into(), json!(uuid("item_id")?)),
        ("源单编号".into(), json!(uuid("doc_id")?)),
        ("过账凭证编号".into(), json!(uuid("posting_id")?)),
    ];
    if let Some(date) = record["due_on"].as_str() {
        facts.push(("到期日".into(), json!(date)));
    }
    if tied > 1 {
        facts.push((
            "并列记录".into(),
            json!(format!("{tied} 笔，展示其中 1 笔")),
        ));
    }
    Ok(facts)
}

fn label(metric: &Metric, operation: Operation) -> String {
    let suffix = match operation {
        Operation::Sum => "总额",
        Operation::Count => "笔数",
        Operation::Min => "最小金额",
        Operation::Max => "最大金额",
        Operation::Detail | Operation::Unsupported => unreachable!("checked operation"),
    };
    format!("{}{suffix}", metric.label)
}

pub(crate) fn inventory_facts(
    analysis: &Analysis,
    rows: &[Value],
    labels: &[Option<String>],
) -> Result<Vec<(String, Value, Option<&'static str>)>, Error> {
    let metric = METRICS.get(&analysis.metric).ok_or(Error::Unavailable)?;
    let Source::Inventory { field } = &metric.source else {
        return Err(Error::Unavailable);
    };
    if !metric.source.operations().contains(&analysis.operation) {
        return Err(Error::Unavailable);
    }
    let name = label(metric, analysis.operation);
    let mut totals: BTreeMap<Option<&str>, i128> = BTreeMap::new();
    for (row, group) in rows.iter().zip(labels) {
        if row["missing"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            return Err(Error::Unavailable);
        }
        let value = minor(&row[field])?;
        let entry = totals
            .entry(group.as_deref())
            .or_insert_with(|| match analysis.operation {
                Operation::Sum => 0,
                _ => value,
            });
        *entry = match analysis.operation {
            Operation::Sum => entry.checked_add(value).ok_or(Error::Unavailable)?,
            Operation::Min => (*entry).min(value),
            Operation::Max => (*entry).max(value),
            _ => return Err(Error::Unavailable),
        };
    }
    if totals.is_empty() {
        return Ok(vec![if analysis.operation == Operation::Sum {
            (name, json!("0.00"), Some("元"))
        } else {
            (name, json!("无匹配记录"), None)
        }]);
    }
    Ok(totals
        .into_iter()
        .map(|(group, value)| {
            let label = group.map_or_else(|| name.clone(), |group| format!("{group} · {name}"));
            (label, json!(format_yuan(value)), Some("元"))
        })
        .collect())
}
