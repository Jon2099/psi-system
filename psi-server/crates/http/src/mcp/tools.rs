use super::*;
use rmcp::model::Tool;
use serde_json::Map;

const MAX_IDS: usize = 200;
const MAX_WINDOW_DAYS: i64 = 366;

pub(super) struct Definition {
    pub name: &'static str,
    description: &'static str,
    scope: &'static str,
    roles: &'static [&'static str],
    required: &'static [&'static str],
    optional: &'static [&'static str],
}
pub(super) const ALL: &[Definition] = &[
    Definition {
        name: "inventory_period_summary",
        description: "按仓库、商品和基本单位查询期初、期末与期间报损",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["start", "end", "timezone"],
        optional: &["warehouse_ids", "sku_ids"],
    },
    Definition {
        name: "inventory_evidence_page",
        description: "分页读取库存报表快照的过账证据",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["evidence_ref"],
        optional: &["limit", "cursor"],
    },
    Definition {
        name: "lot_trace",
        description: "查询批次来源、库存、调拨、发货和召回记录",
        scope: "psi.lot.read",
        roles: report::ROLES,
        required: &["lot_id"],
        optional: &["warehouse_ids", "limit", "cursor"],
    },
    Definition {
        name: "order_fulfillment",
        description: "按订单行查询已收发、退回和待履约数量及财务回执",
        scope: "psi.order.read",
        roles: &[
            "purchaser",
            "salesperson",
            "warehouse_operator",
            "warehouse_supervisor",
        ],
        required: &["order_kind", "order_id"],
        optional: &[],
    },
    Definition {
        name: "psi_member_scope",
        description: "查询成员岗位、仓库授权和成本查看权",
        scope: "psi.member.read",
        roles: &["enterprise_admin"],
        required: &["member_id"],
        optional: &["include_target_ref"],
    },
];

impl Definition {
    pub fn allowed(&self, cred: &Credential, actor: &Member) -> bool {
        cred.scopes.iter().any(|s| s == self.scope)
            && actor.roles.iter().any(|r| self.roles.contains(&r.as_str()))
    }
    pub fn schema(&self) -> Tool {
        let uuid = json!({"type":"string","format":"uuid"});
        let fields: Map<_, _> = self
            .required
            .iter()
            .chain(self.optional)
            .map(|&f| {
                let spec = match f {
                    "order_id" | "member_id" | "lot_id" | "evidence_ref" => uuid.clone(),
                    "warehouse_ids" | "sku_ids" => {
                        json!({"type":"array","items":uuid,"minItems":1,"maxItems":MAX_IDS})
                    }
                    "start" | "end" => json!({"type":"string","format":"date-time"}),
                    "order_kind" => json!({"type":"string","enum":["purchase","sales"]}),
                    "limit" => json!({"type":"integer","minimum":1,"maximum":200}),
                    "include_target_ref" => json!({"type":"boolean"}),
                    _ => json!({"type":"string"}),
                };
                (f.to_owned(), spec)
            })
            .collect();
        let spec = json!({"type":"object","additionalProperties":false,"properties":fields,"required":self.required});
        Tool::new(
            self.name,
            self.description,
            Arc::new(spec.as_object().unwrap().clone()),
        )
    }

    pub async fn execute(
        &self,
        app: &App,
        cred: &Credential,
        actor: &Member,
        mut args: Map<String, Value>,
    ) -> Result<Value, Error> {
        if self.required.iter().any(|k| !args.contains_key(*k))
            || args.iter().any(|(k, v)| {
                v.is_null()
                    || !(self.required.contains(&k.as_str()) || self.optional.contains(&k.as_str()))
            })
        {
            return Err(Error::Invalid);
        }
        if ["warehouse_ids", "sku_ids"].iter().any(|k| {
            args.get(*k)
                .and_then(Value::as_array)
                .is_some_and(|a| a.len() > MAX_IDS)
        }) {
            return Err(Error::ReportRange);
        }
        let id = |args: &mut Map<String, Value>, key: &str| {
            serde_json::from_value::<Uuid>(args.remove(key).ok_or(Error::Invalid)?)
                .map_err(|_| Error::Invalid)
        };
        let org = cred.org;
        let user = &cred.user;
        match self.name {
            "inventory_period_summary" => {
                let input: report::InventoryPeriod =
                    serde_json::from_value(Value::Object(args)).map_err(|_| Error::Invalid)?;
                let start = input
                    .period
                    .start
                    .parse::<chrono::DateTime<chrono::Utc>>()
                    .map_err(|_| Error::Invalid)?;
                let end = input
                    .period
                    .end
                    .parse::<chrono::DateTime<chrono::Utc>>()
                    .map_err(|_| Error::Invalid)?;
                if end - start > chrono::Duration::days(MAX_WINDOW_DAYS) {
                    return Err(Error::ReportRange);
                }
                let key = Uuid::now_v7().to_string();
                let cmd = Command {
                    org,
                    issuer: &user.iss,
                    subject: user.sub,
                    key: &key,
                    request_id: &key,
                    correlation_id: None,
                };
                let mut summary = report::create(&app.db, cmd, input).await?;
                let rows = summary
                    .as_object_mut()
                    .ok_or(Error::State)?
                    .remove("items")
                    .ok_or(Error::State)?;
                summary["rows"] = rows;
                inventory_window(summary)
            }
            "inventory_evidence_page" => {
                let reference = id(&mut args, "evidence_ref")?;
                let page =
                    serde_json::from_value(Value::Object(args)).map_err(|_| Error::Invalid)?;
                let result = super::super::report::read_evidence(
                    app,
                    user,
                    org,
                    report::Kind::Inventory,
                    reference,
                    page,
                )
                .await?
                .0;
                inventory_window(result)
            }
            "lot_trace" => {
                let lot_id = id(&mut args, "lot_id")?;
                let mut selected: Option<Vec<Uuid>> = args
                    .remove("warehouse_ids")
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|_| Error::Invalid)?;
                if let Some(ws) = &mut selected {
                    if ws.is_empty() {
                        return Err(Error::Invalid);
                    }
                    if ws.iter().any(|w| !actor.warehouse_ids.contains(w)) {
                        return Err(Error::Hidden);
                    }
                    ws.sort_unstable();
                    ws.dedup();
                }
                let visible = selected.as_ref().unwrap_or(&actor.warehouse_ids).clone();
                let page: Page =
                    serde_json::from_value(Value::Object(args)).map_err(|_| Error::Invalid)?;
                let mut result =
                    lot::read_trace(app, user, org, lot_id, lot::TraceKind::Lot, selected, page)
                        .await?
                        .0;
                result["warehouse_ids"] = json!(visible);
                Ok(result)
            }
            "order_fulfillment" => {
                let order = id(&mut args, "order_id")?;
                let name = args["order_kind"].as_str().ok_or(Error::Invalid)?;
                let kind = match name {
                    "purchase" => OrderKind::Purchase,
                    "sales" => OrderKind::Sales,
                    _ => return Err(Error::Invalid),
                };
                let (mut tx, member) =
                    super::super::purchase::reader(app, user, org, kind.roles()).await?;
                let data = sqlx::query_scalar(include_str!("../../sql/order_fulfillment.sql"))
                    .bind(org)
                    .bind(member)
                    .bind(order)
                    .bind(name)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or(Error::Hidden)?;
                tx.commit().await?;
                Ok(data)
            }
            "psi_member_scope" => {
                let target = id(&mut args, "member_id")?;
                let issue = args
                    .get("include_target_ref")
                    .map(|v| v.as_bool().ok_or(Error::Invalid))
                    .transpose()?
                    .unwrap_or(false);
                member::read(app, cred, target, issue).await
            }
            _ => Err(Error::Invalid),
        }
    }
}

fn inventory_window(mut data: Value) -> Result<Value, Error> {
    let scope = &data["scope"];
    if scope["time_field"] != "stock_entry.posted_at" {
        return Err(Error::Hidden);
    }
    let end: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(scope["end"].clone()).map_err(|_| Error::State)?;
    let read_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(data["snapshot_at"].clone()).map_err(|_| Error::State)?;
    let mut missing: Vec<String> =
        serde_json::from_value(data.get("missing").cloned().unwrap_or_else(|| json!([])))
            .map_err(|_| Error::State)?;
    data["timezone"] = scope["timezone"].clone();
    data["start_inclusive"] = data["scope"]["start"].clone();
    data["as_of_exclusive"] = data["scope"]["end"].clone();
    data["warehouse_ids"] = data["scope"]["warehouse_ids"].clone();
    // Posting seals enforce equality between each entry timestamp and its posting header.
    data["time_basis"] = json!("posting.posted_at");
    data["covered_until"] = json!(end.min(read_at));
    data["read_at"] = json!(read_at);
    let fields = data.as_object_mut().ok_or(Error::State)?;
    let watermark = fields.remove("watermark").unwrap_or(Value::Null);
    fields.insert("source_watermark".into(), watermark);
    if end > read_at {
        missing.push("PERIOD_NOT_CLOSED".into());
        if let Some(rows) = fields.get_mut("rows").and_then(Value::as_array_mut) {
            for row in rows {
                // The final balance and loss for an open period are still unknown.
                row.as_object_mut().ok_or(Error::State)?.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "sku_id" | "sku_name" | "base_unit" | "missing"
                    )
                });
            }
        }
    }
    data["coverage"] = json!(if missing.is_empty() {
        "complete"
    } else {
        "partial"
    });
    if !missing.is_empty() {
        data["missing"] = json!(missing);
    }
    Ok(data)
}
