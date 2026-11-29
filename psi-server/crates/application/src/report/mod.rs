use crate::command::{Command, Error, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub const MAX_REPORT_IDS: usize = 200;
pub const MAX_REPORT_WINDOW: chrono::Duration = chrono::Duration::days(366);

pub const ROLES: &[&str] = &[
    "purchaser",
    "salesperson",
    "warehouse_operator",
    "warehouse_supervisor",
    "quality_inspector",
    "quality_supervisor",
];
#[derive(Default, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    #[default]
    PostedAt,
    BusinessDate,
}
#[derive(Deserialize, Serialize)]
pub struct Period {
    #[serde(default)]
    pub basis: Basis,
    pub start: String,
    pub end: String,
    pub timezone: String,
    pub warehouse_ids: Option<Vec<Uuid>>,
    pub sku_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryPeriod {
    #[serde(flatten)]
    pub period: Period,
    pub include_transit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by: Option<InventoryGrouping>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryGrouping {
    Warehouse,
}

#[derive(Default, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    #[default]
    Sku,
    Warehouse,
    Customer,
    Order,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SalesPeriod {
    #[serde(flatten)]
    pub period: Period,
    pub customer_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    #[serde(default)]
    pub group_by: GroupBy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Inventory,
    Sales,
}

impl Kind {
    pub fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Inventory => ROLES,
            Self::Sales => &["salesperson", "warehouse_operator", "warehouse_supervisor"],
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Inventory => "inventory_period_summary",
            Self::Sales => "sales_contribution",
        }
    }
    fn action(self) -> &'static str {
        match self {
            Self::Inventory => "report.inventory",
            Self::Sales => "report.sales",
        }
    }
}
#[derive(sqlx::FromRow)]
struct Header {
    history_incomplete: bool,
    params: Value,
    summary: Value,
    snapshot_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    watermark: Option<String>,
    row_count: i32,
    expired: bool,
}
const SUMMARY_FIELDS: &[&str] = &[
    "missing",
    "sku_id",
    "sku_name",
    "sku_specification",
    "warehouse_id",
    "warehouse_name",
    "warehouse_code",
    "in_transit",
    "base_unit",
    "opening_qty",
    "closing_qty",
    "inbound_qty",
    "outbound_qty",
    "loss_qty",
    "closing_in_transit_qty",
];
const COST_FIELDS: &[&str] = &[
    "opening_value_minor",
    "closing_value_minor",
    "loss_value_minor",
    "closing_in_transit_value_minor",
];
const EVIDENCE_FIELDS: &[&str] = &[
    "entry_id",
    "posting_id",
    "doc_id",
    "doc_no",
    "doc_kind",
    "doc_line_id",
    "original_line_id",
    "dispatch_line_id",
    "warehouse_id",
    "in_transit",
    "posted_at",
    "business_date",
    "sku_id",
    "base_unit",
    "tracking_mode",
    "lot_id",
    "internal_no",
    "serial_id",
    "serial_no",
    "quality",
    "delta_qty",
    "loss",
    "loss_reason_code",
];

const SALES_FIELDS: &[&str] = &[
    "sku_id",
    "sku_name",
    "base_unit",
    "warehouse_id",
    "customer_id",
    "order_id",
    "unattributed_loss",
    "ordered_qty",
    "confirmed_amount_minor",
    "order_time_missing",
    "net_sold_qty",
    "net_sales_minor",
];
const SALES_COST: &[&str] = &["sales_cost_minor", "contribution_minor", "loss_value_minor"];
const SALES_EVIDENCE: &[&str] = &[
    "source",
    "sku_id",
    "base_unit",
    "warehouse_id",
    "order_id",
    "order_no",
    "order_line_id",
    "customer_id",
    "doc_id",
    "doc_no",
    "doc_line_id",
    "posting_id",
    "original_line_id",
    "entry_id",
    "in_transit",
    "business_date",
    "event_at",
    "ordered_qty",
    "confirmed_amount_minor",
    "net_sold_qty",
    "net_sales_minor",
];

async fn access(
    kind: Kind,
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    include_summary: bool,
) -> Result<(Header, bool)> {
    let h:Option<Header>=sqlx::query_as("SELECT params,kind='inventory_period_summary' AND coalesce((params->>'history_incomplete')::boolean,coalesce(summary,'[]') @? '$[*].missing') AS history_incomplete,CASE WHEN $4 THEN coalesce(summary,'[]') ELSE '[]' END AS summary,snapshot_at,expires_at,watermark,row_count,
        expires_at<=clock_timestamp() OR status='expired' AS expired FROM report_snapshot WHERE org_id=$1 AND id=$2 AND created_by=$3 AND kind=$5")
        .bind(org).bind(id).bind(member.to_string()).bind(include_summary).bind(kind.name()).fetch_optional(&mut *db).await?;
    let Some(h) = h else {
        let own_expired:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM command_result WHERE org_id=$1 AND actor_ref=$2 AND resource_id=$3
            AND command_type=$4 AND (response_body->>'expires_at')::timestamptz<=clock_timestamp())")
            .bind(org).bind(member.to_string()).bind(id).bind(kind.action()).fetch_one(&mut *db).await?;
        return Err(if own_expired {
            Error::ReportExpired
        } else {
            Error::Hidden
        });
    };
    if h.expired {
        return Err(Error::ReportExpired);
    }
    let warehouses: Vec<Uuid> =
        serde_json::from_value(h.params["warehouse_ids"].clone()).map_err(|_| Error::State)?;
    let granted:i64=sqlx::query_scalar("SELECT count(*) FROM business_warehouse_grant WHERE org_id=$1 AND member_id=$2 AND warehouse_id=ANY($3)")
        .bind(org).bind(member).bind(&warehouses).fetch_one(&mut *db).await?;
    if granted != warehouses.len() as i64 {
        return Err(Error::Hidden);
    }
    let cost: bool = sqlx::query_scalar("SELECT cost_access FROM member WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(member)
        .fetch_one(db)
        .await?;
    let permitted = cost && h.params["cost_at_creation"] == true;
    if kind == Kind::Sales && !permitted {
        return Err(Error::Denied);
    }
    Ok((h, permitted))
}

pub async fn summary(
    kind: Kind,
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
) -> Result<Value> {
    let (mut h, cost) = access(kind, db, org, member, id, true).await?;
    let (fields, costs) = match kind {
        Kind::Inventory => (SUMMARY_FIELDS, COST_FIELDS),
        Kind::Sales => (SALES_FIELDS, SALES_COST),
    };
    for item in h.summary.as_array_mut().ok_or(Error::State)? {
        item.as_object_mut()
            .ok_or(Error::State)?
            .retain(|k, _| fields.contains(&k.as_str()) || (cost && costs.contains(&k.as_str())));
    }
    let items = h.summary.take();
    let mut result = h.metadata(id, cost)?;
    result["items"] = items;
    Ok(result)
}
impl Header {
    fn metadata(mut self, id: Uuid, cost: bool) -> Result<Value> {
        let params = self.params.as_object_mut().ok_or(Error::State)?;
        params.remove("cost_at_creation");
        params.remove("history_incomplete");
        let mut result = json!({"id":id,"evidence_ref":id,"scope":self.params,"snapshot_at":self.snapshot_at,"expires_at":self.expires_at,
        "watermark":self.watermark,"evidence_count":self.row_count,"cost_visible":cost});
        if self.history_incomplete {
            result["missing"] = json!(["INVENTORY_HISTORY_INCOMPLETE"]);
        }
        if cost {
            result["currency"] = json!("CNY")
        } else {
            result["restricted_fields"] = json!(["cost"])
        }
        Ok(result)
    }
}

#[derive(sqlx::FromRow, Serialize)]
pub struct Evidence {
    pub row_no: i32,
    #[serde(flatten)]
    pub data: Value,
}

#[derive(Clone, Copy)]
pub enum EvidenceRows {
    All,
    NetLoss,
}

pub async fn evidence(
    kind: Kind,
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    after: i32,
    limit: i64,
) -> Result<Vec<Evidence>> {
    Ok(
        evidence_page(kind, db, org, member, id, after, limit, EvidenceRows::All)
            .await?
            .0,
    )
}

pub async fn evidence_page(
    kind: Kind,
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    after: i32,
    limit: i64,
    selection: EvidenceRows,
) -> Result<(Vec<Evidence>, Value)> {
    let (header, cost) = access(kind, db, org, member, id, false).await?;
    let net_loss = matches!(selection, EvidenceRows::NetLoss);
    if net_loss && header.params["loss_basis"] != "net_posted_loss" {
        return Err(Error::Hidden);
    }
    let (plain, costs): (&[&str], &[&str]) = match kind {
        Kind::Inventory => (EVIDENCE_FIELDS, &["delta_value_minor"]),
        Kind::Sales => (SALES_EVIDENCE, SALES_COST),
    };
    let rows: Vec<Evidence> = sqlx::query_as(
        "SELECT r.row_no,(SELECT coalesce(jsonb_object_agg(f.key,f.value),'{}')
        FROM jsonb_each(r.data) f WHERE (f.key=ANY($5) AND NOT (r.field_tags ? f.key))
            OR ($6 AND f.key=ANY($7) AND r.field_tags->>f.key='cost')) AS data
        FROM report_snapshot_row r WHERE r.org_id=$1 AND r.snapshot_id=$2 AND r.row_no>$3
            AND (NOT $8 OR r.data->'loss' = 'true'::jsonb) ORDER BY r.row_no LIMIT $4",
    )
    .bind(org)
    .bind(id)
    .bind(after)
    .bind(limit)
    .bind(plain)
    .bind(cost)
    .bind(costs)
    .bind(net_loss)
    .fetch_all(db)
    .await?;
    let mut metadata = header.metadata(id, cost)?;
    if net_loss {
        metadata["row_kind"] = json!("net_loss");
    }
    Ok((rows, metadata))
}
pub async fn agent_loss_ranking(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    snapshot: Uuid,
    by_cost: bool,
    limit: i64,
) -> Result<Value> {
    let (header, cost) = access(Kind::Inventory, db, org, member, snapshot, false).await?;
    if header.params["loss_basis"] != "net_posted_loss" {
        return Err(Error::Hidden);
    }
    if by_cost && !cost {
        return Err(Error::Denied);
    }
    let rows: Vec<Value> = sqlx::query_scalar(
        "WITH totals AS (
            SELECT data->>'sku_id' sku_id,data->>'lot_id' lot_id,data->>'internal_no' lot_no,
                data->>'base_unit' unit,-sum((data->>'delta_qty')::numeric) qty,
                CASE WHEN $4 THEN -sum((data->>'delta_value_minor')::numeric) END amount
            FROM report_snapshot_row WHERE org_id=$1 AND snapshot_id=$2 AND data->>'loss'='true'
                AND data ? 'lot_id'
            GROUP BY 1,2,3,4
         ), ranked AS (
            SELECT *,row_number() OVER (PARTITION BY CASE WHEN $4 THEN NULL ELSE unit END
                ORDER BY CASE WHEN $4 THEN amount ELSE qty END DESC,sku_id,lot_id) rank
            FROM totals WHERE CASE WHEN $4 THEN amount ELSE qty END>0
         )
         SELECT jsonb_strip_nulls(jsonb_build_object('sku_id',sku_id,'lot_id',lot_id,'lot_no',lot_no,
            'base_unit',unit,'loss_qty',qty::text,'loss_value_minor',amount::text,'rank',rank))
         FROM ranked WHERE rank<=$3 ORDER BY unit,rank",
    ).bind(org).bind(snapshot).bind(limit).bind(by_cost).fetch_all(db).await?;
    let mut result = header.metadata(snapshot, cost)?;
    result["rows"] = json!(rows);
    result["rank_by"] = json!(if by_cost { "cost" } else { "quantity" });
    Ok(result)
}

pub async fn create(pool: &PgPool, cmd: Command<'_>, input: InventoryPeriod) -> Result<Value> {
    build(pool, cmd, Input::Inventory(input), false).await
}
pub async fn create_agent_inventory(
    pool: &PgPool,
    cmd: Command<'_>,
    input: InventoryPeriod,
) -> Result<Value> {
    build(pool, cmd, Input::Inventory(input), true).await
}
pub async fn sales(pool: &PgPool, cmd: Command<'_>, input: SalesPeriod) -> Result<Value> {
    build(pool, cmd, Input::Sales(input), false).await
}
#[derive(Serialize)]
#[serde(untagged)]
enum Input {
    Inventory(InventoryPeriod),
    Sales(SalesPeriod),
}
async fn build(
    pool: &PgPool,
    cmd: Command<'_>,
    mut request: Input,
    agent_loss_basis: bool,
) -> Result<Value> {
    let (kind, input) = match &mut request {
        Input::Inventory(i) => (Kind::Inventory, &mut i.period),
        Input::Sales(s) => (Kind::Sales, &mut s.period),
    };
    for ids in [&mut input.sku_ids, &mut input.warehouse_ids]
        .into_iter()
        .flatten()
    {
        if ids.len() > MAX_REPORT_IDS {
            return Err(Error::ReportRange);
        }
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return Err(Error::Invalid);
        }
    }
    let (start_day, end_day, start_time, end_time) = match input.basis {
        Basis::PostedAt => {
            let start = input
                .start
                .parse::<DateTime<Utc>>()
                .map_err(|_| Error::Invalid)?;
            let end = input
                .end
                .parse::<DateTime<Utc>>()
                .map_err(|_| Error::Invalid)?;
            if start >= end {
                return Err(Error::Invalid);
            }
            if end - start > MAX_REPORT_WINDOW {
                return Err(Error::ReportRange);
            }
            input.start = start.to_rfc3339();
            input.end = end.to_rfc3339();
            (None, None, Some(start), Some(end))
        }
        Basis::BusinessDate => {
            let start = input
                .start
                .parse::<NaiveDate>()
                .map_err(|_| Error::Invalid)?;
            let end = input.end.parse::<NaiveDate>().map_err(|_| Error::Invalid)?;
            if start >= end {
                return Err(Error::Invalid);
            }
            if end - start > MAX_REPORT_WINDOW {
                return Err(Error::ReportRange);
            }
            (Some(start), Some(end), None, None)
        }
    };
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '10s'")
        .execute(&mut *tx)
        .await?;
    let org = cmd.org;
    let member = cmd.require_any_role(&mut tx, kind.roles()).await?;
    let id = Uuid::now_v7();
    let mut logical_request = serde_json::to_vec(&request).expect("serializable report query");
    if agent_loss_basis {
        logical_request.extend_from_slice(b"\0net_posted_loss");
    }
    let hash = Sha256::digest(logical_request);
    if let Some(receipt) = cmd.claim(&mut tx, member, kind.action(), id, &hash).await? {
        let existing = serde_json::from_value(receipt["id"].clone()).map_err(|_| Error::State)?;
        let reply = summary(kind, &mut tx, org, member, existing).await?;
        tx.commit().await?;
        return Ok(reply);
    }
    let input = match &request {
        Input::Inventory(i) => &i.period,
        Input::Sales(s) => &s.period,
    };
    let mut wh:Vec<Uuid>=sqlx::query_scalar("SELECT warehouse_id FROM business_warehouse_grant WHERE org_id=$1 AND member_id=$2 AND kind<>'transit' ORDER BY warehouse_id")
        .bind(org).bind(member).fetch_all(&mut *tx).await?;
    let implicit = input.warehouse_ids.is_none();
    if let Some(selected) = &input.warehouse_ids {
        wh = selected.clone();
    }
    if wh.is_empty() {
        return Err(Error::Denied);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut wh, false)
        .await
        .map_err(|error| match error {
            Error::Denied if agent_loss_basis && !implicit => Error::WarehouseScopeUnavailable,
            other => other.hide_denied(),
        })?;
    let (cost,zone):(bool,bool)=sqlx::query_as("SELECT cost_access,EXISTS(SELECT FROM pg_timezone_names WHERE name=$3) FROM member WHERE org_id=$1 AND id=$2")
        .bind(org).bind(member).bind(&input.timezone).fetch_one(&mut *tx).await?;
    if kind == Kind::Sales && !cost {
        return Err(Error::Denied);
    }
    if !zone {
        return Err(Error::Invalid);
    }
    if let Some(skus) = &input.sku_ids {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM sku WHERE org_id=$1 AND id=ANY($2)")
            .bind(org)
            .bind(skus)
            .fetch_one(&mut *tx)
            .await?;
        if n != skus.len() as i64 {
            return Err(Error::Hidden);
        }
    }

    let all:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM warehouse WHERE org_id=$1 AND NOT system_managed AND kind<>'transit' AND NOT(id=ANY($2)))")
        .bind(org).bind(&wh).fetch_one(&mut *tx).await?;
    let mut params = json!({"basis":input.basis,"start":input.start,"end":input.end,"timezone":input.timezone,
        "warehouse_ids":wh,"sku_ids":input.sku_ids,"coverage":if all {"enterprise"}else{"selected_warehouses"},"cost_at_creation":cost});
    if agent_loss_basis {
        let names: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'name',name) FROM warehouse
            WHERE org_id=$1 AND id=ANY($2) ORDER BY id",
        )
        .bind(org)
        .bind(&wh)
        .fetch_all(&mut *tx)
        .await?;
        params["warehouse_labels"] = json!(names);
    }
    match &request {
        Input::Inventory(i) => {
            let transit = i.include_transit.unwrap_or(implicit);
            if let Some(group) = i.group_by {
                params["group_by"] = json!(group);
            }
            if agent_loss_basis {
                params["loss_basis"] = json!("net_posted_loss");
            }
            params["include_transit"] = json!(transit);
            params["time_field"] = json!(if start_day.is_some() {
                "stock_doc.business_date"
            } else {
                "stock_entry.posted_at"
            });
            if !transit {
                params["coverage"] = json!("selected_warehouses");
            }
            sqlx::query(include_str!("snapshot.sql"))
                .bind(org)
                .bind(id)
                .bind(member.to_string())
                .bind(&wh)
                .bind(&input.sku_ids)
                .bind(transit)
                .bind(start_day)
                .bind(end_day)
                .bind(start_time)
                .bind(end_time)
                .bind(cost)
                .bind(params)
                .bind(agent_loss_basis)
                .bind(i.group_by.is_some())
                .execute(&mut *tx)
                .await?;
        }
        Input::Sales(s) => {
            let available: bool = sqlx::query_scalar(
                "SELECT ($2::uuid IS NULL OR EXISTS(SELECT FROM partner WHERE org_id=$1 AND id=$2 AND is_customer))
                AND ($3::uuid IS NULL OR EXISTS(SELECT FROM sales_order_line WHERE org_id=$1 AND order_id=$3 AND warehouse_id=ANY($4)))")
                .bind(org).bind(s.customer_id).bind(s.order_id).bind(&wh).fetch_one(&mut *tx).await?;
            if !available {
                return Err(Error::Hidden);
            }
            params["group_by"] = json!(s.group_by);
            params["customer_id"] = json!(s.customer_id);
            params["order_id"] = json!(s.order_id);
            params["time_field"] = json!(if start_day.is_some() {
                "business_date"
            } else {
                "confirmed_at_or_posted_at"
            });
            params["sales_basis"] = json!("tax_inclusive_net_sales");
            params["cost_basis"] = json!("posted_inventory_cost");
            params["loss_scope"] = json!(if s.customer_id.is_some() || s.order_id.is_some() {
                "not_attributable"
            } else {
                "warehouse_and_sku"
            });
            sqlx::query(include_str!("sales.sql"))
                .bind(org)
                .bind(id)
                .bind(member.to_string())
                .bind(&wh)
                .bind(&input.sku_ids)
                .bind(start_day)
                .bind(end_day)
                .bind(start_time)
                .bind(end_time)
                .bind(s.customer_id)
                .bind(s.order_id)
                .bind(params)
                .execute(&mut *tx)
                .await?;
        }
    }
    let reply = summary(kind, &mut tx, org, member, id).await?;
    let receipt = json!({"id":id,"expires_at":reply["expires_at"]});
    cmd.finish(&mut tx, member, kind.action(), id, 201, &receipt)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_reports_are_rejected_before_acquiring_a_connection() -> anyhow::Result<()> {
        let pool =
            sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://127.0.0.1:1/unused")?;
        pool.close().await;
        let command = || Command {
            org: Uuid::nil(),
            issuer: "test",
            subject: Uuid::nil(),
            key: "test",
            request_id: "test",
            correlation_id: None,
        };
        let inventory = serde_json::from_value(json!({
            "start": "2024-01-01T00:00:00Z", "end": "2025-01-01T00:00:01Z", "timezone": "UTC"
        }))?;
        assert!(matches!(
            create(&pool, command(), inventory).await,
            Err(Error::ReportRange)
        ));
        let sales_period = serde_json::from_value(json!({
            "basis": "business_date", "start": "2024-01-01", "end": "2025-01-02", "timezone": "UTC"
        }))?;
        assert!(matches!(
            sales(&pool, command(), sales_period).await,
            Err(Error::ReportRange)
        ));
        let inventory = serde_json::from_value(json!({
            "start": "2025-01-01T00:00:00Z", "end": "2025-02-01T00:00:00Z", "timezone": "UTC",
            "sku_ids": vec![Uuid::nil(); MAX_REPORT_IDS + 1]
        }))?;
        assert!(matches!(
            create_agent_inventory(&pool, command(), inventory).await,
            Err(Error::ReportRange)
        ));
        Ok(())
    }
}
