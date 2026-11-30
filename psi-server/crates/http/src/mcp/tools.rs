use super::*;
use rmcp::model::Tool;
use serde_json::Map;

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
        name: "psi_self_organization",
        description: "核验当前主体在本企业的有效进销存成员身份及角色",
        scope: "psi.inventory.read",
        roles: &[],
        required: &[],
        optional: &[],
    },
    Definition {
        name: "inventory_period_summary",
        description: "按仓库、商品和基本单位查询期初、期末与期间报损",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["start", "end", "timezone"],
        optional: &["warehouse_ids", "sku_ids", "group_by"],
    },
    Definition {
        name: "inventory_evidence_page",
        description: "分页读取库存报表快照的过账证据，可只读净报损及冲销",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["evidence_ref"],
        optional: &["limit", "cursor", "row_kind"],
    },
    Definition {
        name: "inventory_loss_ranking",
        description: "按原快照在已授权全部批次中计算净报损排行",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["evidence_ref", "rank_by"],
        optional: &["limit"],
    },
    Definition {
        name: "inventory_catalogue_match",
        description: "按名称或编码匹配当前可见的商品或仓库",
        scope: "psi.inventory.read",
        roles: report::ROLES,
        required: &["kind", "query"],
        optional: &[],
    },
    Definition {
        name: "lot_trace",
        description: "查询批次追溯记录，或单独查询已生效召回单的登记原因",
        scope: "psi.lot.read",
        roles: report::ROLES,
        required: &["lot_id"],
        optional: &["warehouse_ids", "limit", "cursor", "recall_only"],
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
        optional: &["as_of", "include_sales_documents"],
    },
    Definition {
        name: "purchase_order_candidates",
        description: "列出可见的已确认采购单，只返回待用户核对的单号和业务日期",
        scope: "psi.order.read",
        roles: &["purchaser", "warehouse_operator", "warehouse_supervisor"],
        required: &[],
        optional: &["doc_no"],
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
            && (self.roles.is_empty()
                || actor.roles.iter().any(|r| self.roles.contains(&r.as_str())))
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
                        json!({"type":"array","items":uuid,"minItems":1,"maxItems":report::MAX_REPORT_IDS})
                    }
                    "start" | "end" => json!({"type":"string","format":"date-time"}),
                    "order_kind" => json!({"type":"string","enum":["purchase","sales"]}),
                    "as_of" => json!({"type":"string","format":"date-time"}),
                    "rank_by" => json!({"type":"string","enum":["quantity","cost"]}),
                    "group_by" => json!({"type":"string","enum":["warehouse"]}),
                    "row_kind" => json!({"type":"string","enum":["net_loss"]}),
                    "kind" => json!({"type":"string","enum":["sku","warehouse"]}),
                    "query" | "doc_no" => json!({"type":"string","minLength":1,"maxLength":100}),
                    "limit" => json!({"type":"integer","minimum":1,"maximum":200}),
                    "include_target_ref" | "include_sales_documents" | "recall_only" => json!({"type":"boolean"}),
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
                .is_some_and(|a| a.len() > report::MAX_REPORT_IDS)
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
            "psi_self_organization" => Ok(json!({"org_id":org,"active":true,"roles":actor.roles})),
            "inventory_period_summary" => {
                let input: report::InventoryPeriod =
                    serde_json::from_value(Value::Object(args)).map_err(|_| Error::Invalid)?;
                let key = Uuid::now_v7().to_string();
                let cmd = Command {
                    org,
                    issuer: &user.iss,
                    subject: user.sub,
                    key: &key,
                    request_id: &key,
                    correlation_id: None,
                };
                let mut summary = report::create_agent_inventory(&app.db, cmd, input).await?;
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
                let rows = match args.remove("row_kind") {
                    None => report::EvidenceRows::All,
                    Some(value) if value == "net_loss" => report::EvidenceRows::NetLoss,
                    _ => return Err(Error::Invalid),
                };
                let page =
                    serde_json::from_value(Value::Object(args)).map_err(|_| Error::Invalid)?;
                let result = super::super::report::read_evidence(
                    app,
                    user,
                    org,
                    report::Kind::Inventory,
                    reference,
                    page,
                    rows,
                )
                .await?
                .0;
                inventory_window(result)
            }
            "inventory_loss_ranking" => {
                let snapshot = id(&mut args, "evidence_ref")?;
                let by_cost = match args["rank_by"].as_str() {
                    Some("cost") => true,
                    Some("quantity") => false,
                    _ => return Err(Error::Invalid),
                };
                let limit = args
                    .get("limit")
                    .map_or(Some(5), Value::as_i64)
                    .filter(|limit| (1..=20).contains(limit))
                    .ok_or(Error::Invalid)?;
                let (mut tx, member) =
                    super::super::purchase::reader(app, user, org, report::ROLES).await?;
                let result =
                    report::agent_loss_ranking(&mut tx, org, member, snapshot, by_cost, limit)
                        .await?;
                tx.commit().await?;
                inventory_window(result)
            }
            "inventory_catalogue_match" => {
                let kind = args["kind"].as_str().ok_or(Error::Invalid)?;
                let query = args["query"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| (1..=100).contains(&value.chars().count()))
                    .ok_or(Error::Invalid)?;
                let sql = match kind {
                    "warehouse" => "select jsonb_build_object('id',w.id,'name',w.name,'code',w.code)
                        from warehouse w join business_warehouse_grant g on (g.org_id,g.warehouse_id)=(w.org_id,w.id)
                        where w.org_id=$1 and g.member_id=$2 and w.enabled
                        and (lower(w.name)=lower($3) or lower(w.code)=lower($3)
                         or strpos(lower(w.name),lower($3))>0)
                        order by (lower(w.name)=lower($3) or lower(w.code)=lower($3)) desc,w.code,w.id limit 11",
                    "sku" => "select jsonb_build_object('id',s.id,'name',s.name,'code',s.code,'specification',s.specification)
                        from sku s where s.org_id=$1 and s.enabled
                        and exists(select from business_warehouse_grant g where g.org_id=$1 and g.member_id=$2)
                        and (lower(s.name)=lower($3) or lower(s.code)=lower($3)
                         or strpos(lower(s.name),lower($3))>0)
                        order by (lower(s.name)=lower($3) or lower(s.code)=lower($3)) desc,s.code,s.id limit 11",
                    _ => return Err(Error::Invalid),
                };
                let (mut tx, member) =
                    super::super::purchase::reader(app, user, org, report::ROLES).await?;
                let mut items: Vec<Value> = sqlx::query_scalar(sql)
                    .bind(org)
                    .bind(member)
                    .bind(query)
                    .fetch_all(&mut *tx)
                    .await?;
                tx.commit().await?;
                let coverage = if items.len() > 10 {
                    "partial"
                } else {
                    "complete"
                };
                items.truncate(10);
                Ok(json!({"kind":kind,"query":query,"items":items,"coverage":coverage}))
            }
            "lot_trace" => {
                let lot_id = id(&mut args, "lot_id")?;
                let kind = match args.remove("recall_only") {
                    Some(Value::Bool(true)) => lot::TraceKind::Recall,
                    None | Some(Value::Bool(false)) => lot::TraceKind::Lot,
                    _ => return Err(Error::Invalid),
                };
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
                let mut result = lot::read_trace(app, user, org, lot_id, kind, selected, page)
                    .await?
                    .0;
                result["warehouse_ids"] = json!(visible);
                Ok(result)
            }
            "purchase_order_candidates" => {
                let doc_no = args
                    .get("doc_no")
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|s| {
                                (1..=100).contains(&s.chars().count())
                                    && s.trim() == *s
                                    && !s.chars().any(char::is_control)
                            })
                            .ok_or(Error::Invalid)
                    })
                    .transpose()?;
                let (mut tx, member) =
                    super::super::purchase::reader(app, user, org, OrderKind::Purchase.roles())
                        .await?;
                let mut items: Vec<Value> =
                    sqlx::query_scalar(include_str!("../../sql/purchase_order_candidates.sql"))
                        .bind(org)
                        .bind(member)
                        .bind(doc_no)
                        .fetch_all(&mut *tx)
                        .await?;
                tx.commit().await?;
                let coverage = if items.len() > 10 {
                    "partial"
                } else {
                    "complete"
                };
                items.truncate(10);
                Ok(json!({"doc_no":doc_no,"items":items,"coverage":coverage}))
            }
            "order_fulfillment" => {
                let order = id(&mut args, "order_id")?;
                let name = args["order_kind"].as_str().ok_or(Error::Invalid)?;
                let kind = match name {
                    "purchase" => OrderKind::Purchase,
                    "sales" => OrderKind::Sales,
                    _ => return Err(Error::Invalid),
                };
                let as_of: Option<chrono::DateTime<chrono::Utc>> = args
                    .get("as_of")
                    .map(|value| {
                        value
                            .as_str()
                            .and_then(|text| text.parse().ok())
                            .filter(|time| name == "purchase" && *time <= chrono::Utc::now())
                            .ok_or(Error::Invalid)
                    })
                    .transpose()?;
                let sales_documents = args
                    .get("include_sales_documents")
                    .map(|value| value.as_bool().ok_or(Error::Invalid))
                    .transpose()?
                    .unwrap_or(false);
                if sales_documents && name != "sales" {
                    return Err(Error::Invalid);
                }
                let (mut tx, member) =
                    super::super::purchase::reader(app, user, org, kind.roles()).await?;
                let data = sqlx::query_scalar(include_str!("../../sql/order_fulfillment.sql"))
                    .bind(org)
                    .bind(member)
                    .bind(order)
                    .bind(name)
                    .bind(as_of)
                    .bind(sales_documents)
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
                        "sku_id"
                            | "sku_name"
                            | "base_unit"
                            | "missing"
                            | "warehouse_id"
                            | "warehouse_name"
                            | "warehouse_code"
                            | "in_transit"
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
