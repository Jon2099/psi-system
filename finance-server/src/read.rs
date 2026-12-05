mod aging;
use crate::{
    App,
    auth::{Actor, Identity},
    error::{Error, Result},
    missing,
};
pub(crate) use aging::aging;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use uuid::Uuid;

pub type Params = BTreeMap<String, String>;
pub const READERS: &[&str] = &["cashier", "allocator", "approver", "reconciler", "viewer"];

pub fn report_offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("report offset")
}

#[derive(Clone, Copy, Debug, Serialize)]
pub enum Resource {
    Open,
    Settlement,
    Allocation,
    Instruction,
    Difference,
    Member,
    Bank,
    Payee,
}

impl Resource {
    fn view(self) -> &'static str {
        match self {
            Self::Open => "finance_open_read",
            Self::Settlement => "finance_settlement_read",
            Self::Allocation => "finance_allocation_read",
            Self::Instruction => "finance_instruction_read",
            Self::Difference => "finance_difference_read",
            Self::Member => "finance_member_read",
            Self::Bank => "finance_bank_read",
            Self::Payee => "finance_payee_read",
        }
    }
    pub fn read_roles(self) -> &'static [&'static str] {
        match self {
            Self::Difference => &["reconciler"],
            Self::Member => &["admin"],
            Self::Bank | Self::Payee => &["cashier", "admin", "approver", "reconciler"],
            _ => READERS,
        }
    }
    fn field(self, field: &str, val: &str) -> Result<()> {
        let grammar = match (self, field) {
            (Self::Open, "posting_id" | "line_id" | "partner_id")
            | (Self::Settlement, "partner_id" | "instruction_id")
            | (Self::Allocation, "item_id" | "settlement_id")
            | (Self::Instruction, "partner_id")
            | (Self::Payee, "partner_id") => "uuid",
            (Self::Open, "due_on") if val == "undated" => return Ok(()),
            (Self::Open, "direction") => "debit credit",
            (Self::Open, "outstanding") => "true false",
            (Self::Open, "due_on")
            | (Self::Settlement, "bank_business_date")
            | (Self::Difference, "statement_date") => "date",
            (Self::Open, "book") => "customer supplier",
            (Self::Open, "currency") => "CNY",
            (Self::Settlement, "source") => "bank cash payment reversal",
            (Self::Settlement, "status") => "draft posted reversed rejected",
            (Self::Instruction, "kind") => "collection payout refund",
            (Self::Instruction, "status") => {
                "draft approved processing unknown review succeeded failed rejected"
            }
            (Self::Instruction, "pending_my_approval")
            | (Self::Member, "enabled")
            | (Self::Payee, "has_duplicate_token") => "true false",
            (Self::Difference, "status") => "open resolved",
            (Self::Difference, "reason_code" | "source") => "text",
            (Self::Member, "role") => "cashier approver allocator viewer reconciler admin",
            (Self::Bank, "kind") => "bank cash",
            (Self::Payee, "status") => "pending verified disabled",
            _ => return Err(Error::bad("INVALID_FILTER")),
        };
        let valid = match grammar {
            "uuid" => Uuid::parse_str(val).is_ok(),
            "date" => NaiveDate::parse_from_str(val, "%Y-%m-%d").is_ok(),
            "text" => !val.is_empty() && val.len() <= 128,
            _ => grammar.split(' ').any(|value| value == val),
        };
        if valid {
            Ok(())
        } else {
            Err(Error::bad("INVALID_FILTER"))
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    scope: Value,
    position: String,
    expires: i64,
}
fn mac(key: &[u8], bytes: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("valid signing key");
    mac.update(bytes);
    mac
}
fn encode(app: &App, scope: Value, position: String) -> String {
    let bytes = serde_json::to_vec(&Cursor {
        scope,
        position,
        expires: Utc::now().timestamp() + 900,
    })
    .expect("cursor JSON");
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&bytes),
        URL_SAFE_NO_PAD.encode(mac(&app.cursor_key, &bytes).finalize().into_bytes())
    )
}
fn decode<T: std::str::FromStr>(
    app: &App,
    scope: &Value,
    input: Option<String>,
) -> Result<Option<T>> {
    let Some(input) = input else {
        return Ok(None);
    };
    let fail = || Error::bad("INVALID_CURSOR");
    if input.len() > 8192 {
        return Err(fail());
    }
    let (bytes, signature) = input.split_once('.').ok_or_else(fail)?;
    let bytes = URL_SAFE_NO_PAD.decode(bytes).map_err(|_| fail())?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| fail())?;
    mac(&app.cursor_key, &bytes)
        .verify_slice(&signature)
        .map_err(|_| fail())?;
    let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| fail())?;
    if &cursor.scope != scope {
        return Err(fail());
    }
    if cursor.expires <= Utc::now().timestamp() {
        return Err(Error::new(StatusCode::GONE, "CURSOR_EXPIRED"));
    }
    Ok(Some(cursor.position.parse().map_err(|_| fail())?))
}

fn take<T: std::str::FromStr>(params: &mut Params, name: &str) -> Result<Option<T>> {
    params
        .remove(name)
        .map(|s| s.parse().map_err(|_| Error::bad("INVALID_FILTER")))
        .transpose()
}
fn limit(params: &mut Params) -> Result<i64> {
    let value = take(params, "limit")?.unwrap_or(50);
    if !(1..=200).contains(&value) {
        return Err(Error::bad("INVALID_LIMIT"));
    }
    Ok(value)
}

pub async fn organizations(
    app: &App,
    conn: &mut PgConnection,
    identity: &Identity,
    mut params: Params,
) -> Result<Value> {
    let limit = limit(&mut params)?;
    let input = params.remove("cursor");
    if !params.is_empty() {
        return Err(Error::bad("INVALID_FILTER"));
    }
    let scope = json!([
        "organizations",
        identity.issuer,
        identity.subject,
        identity.org_scope
    ]);
    let after: Option<Uuid> = decode(app, &scope, input)?;
    let rows: Vec<(Uuid,Uuid)> = sqlx::query_as("SELECT org_id,id FROM finance_member WHERE issuer=$1 AND subject=$2
        AND enabled AND ($3::uuid IS NULL OR org_id>$3) AND ($4::uuid IS NULL OR org_id=$4) ORDER BY org_id LIMIT $5")
        .bind(&identity.issuer).bind(&identity.subject).bind(after).bind(identity.org_scope).bind(limit+1).fetch_all(conn).await?;
    let next = rows
        .get(limit as usize)
        .map(|_| encode(app, scope, rows[limit as usize - 1].0.to_string()));
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(|(org, id)| {
            let mut entry = json!({"org_id":org,"member_id":id});
            if let Some(name) = app.organization_names.get(&org) {
                entry["name"] = json!(name);
            }
            entry
        })
        .collect::<Vec<_>>();
    Ok(json!({"items":items,"next_cursor":next,"read_at":Utc::now()}))
}

async fn enrich(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    resource: Resource,
    detail: Option<Uuid>,
    channel: bool,
    data: &mut Value,
) -> Result<()> {
    match resource {
        Resource::Settlement
            if !actor.has("cashier") && !actor.has("reconciler") && !actor.has("approver") =>
        {
            if let Some(obj) = data.as_object_mut() {
                obj.remove("evidence_ref");
                obj.remove("bank_reference");
            }
        }
        Resource::Difference
            if actor.has("reconciler")
                && detail.is_some()
                && data["source"] == "psi_trade_scan" =>
        {
            if let Some(evidence) = sqlx::query_scalar::<_,Value>("SELECT evidence FROM trade_scan_difference_evidence WHERE org_id=$1 AND difference_id=$2")
                .bind(actor.org).bind(detail).fetch_optional(&mut *conn).await? {
                data["trade_evidence"] = evidence;
            }
        }
        Resource::Member if detail.is_some() => {
            data["allowed_actions"] = json!(["roles.replace", "status.update"]);
            data["read_at"] = json!(Utc::now());
        }
        Resource::Instruction => {
            let mut allowed = Vec::new();
            let own = data["requested_by"] == json!(actor.id);
            match data["status"].as_str() {
                Some("draft") if !own && actor.has("approver") => {
                    if app.simulation {
                        allowed.push("approve");
                    }
                    allowed.push("reject");
                }
                Some("failed") => {
                    if app.simulation && actor.has("cashier") {
                        allowed.push("retry");
                    }
                    if !own && actor.has("approver") {
                        allowed.push("confirm_success");
                    }
                }
                Some("review") if !own && actor.has("approver") => allowed.push("confirm_success"),
                _ => (),
            };
            data["allowed_actions"] = json!(allowed);
            let visibility = actor.has("approver") || actor.has("reconciler");
            let merchant = data["merchant_id"]
                .as_str()
                .and_then(|v| Uuid::parse_str(v).ok());
            if !visibility && let Some(obj) = data.as_object_mut() {
                obj.remove("payee_snapshot");
                obj.remove("operation_id");
            }
            if let Some(id) = detail {
                let sources: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object(
                    'item_id',item_id,'amount_minor',amount_minor::text,'status',status,'consumed_minor',consumed_minor::text,
                    'released_minor',released_minor::text,'consumed_settlement_id',consumed_settlement_id)
                    FROM instruction_hold WHERE org_id=$1 AND instruction_id=$2 ORDER BY item_id")
                    .bind(actor.org).bind(id).fetch_all(&mut *conn).await?;
                data["source_items"] = json!(sources);
            }
            if channel {
                let permitted: bool = if let Some(merchant) = merchant {
                    let scope: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM finance_merchant_read
                        WHERE org_id=$1 AND member_id=$2 AND merchant_id=$3)",
                    )
                    .bind(actor.org)
                    .bind(actor.id)
                    .bind(merchant)
                    .fetch_one(&mut *conn)
                    .await?;
                    visibility && (scope || (app.simulation && app.account.is_none()))
                } else {
                    false
                };
                data["channel"] = if !permitted {
                    json!({"coverage":"partial","missing":"restricted","read_at":Utc::now()})
                } else if let (Some(merchant), Some(id)) = (merchant, detail)
                    && app.simulation
                {
                    match payment_simulator::projection(
                        conn,
                        actor.org,
                        merchant,
                        id,
                        actor.has("reconciler"),
                    )
                    .await
                    {
                        Ok(Some(mut value)) => {
                            value["coverage"] = json!("complete");
                            value["read_at"] = json!(Utc::now());
                            value
                        }
                        Ok(None) => {
                            json!({"coverage":"partial","missing":"not_yet_observed","read_at":Utc::now()})
                        }
                        Err(error) => {
                            tracing::warn!(%error,"payment projection unavailable");
                            json!({"coverage":"partial","missing":"source_unavailable","read_at":Utc::now()})
                        }
                    }
                } else {
                    json!({"coverage":"partial","missing":"source_unavailable","read_at":Utc::now()})
                };
            }
        }
        _ => (),
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Snapshot {
    snapshot_id: Uuid,
    items: Value,
    allocations: Value,
    settlements: Option<Value>,
    #[sqlx(flatten)]
    projected: Projection,
}

#[derive(sqlx::FromRow)]
struct Projection {
    stream_id: Option<Uuid>,
    timeline: Option<i32>,
    through_lsn: Option<String>,
    valid: Option<bool>,
}

async fn snapshot(conn: &mut PgConnection, org: Uuid, cutoff: DateTime<Utc>) -> Result<Snapshot> {
    if cutoff > Utc::now() {
        return Err(Error::invalid("INVALID_CUTOFF"));
    }
    if !cutoff.timestamp_subsec_nanos().is_multiple_of(1_000) {
        return Err(Error::invalid("HISTORY_NOT_COVERED"));
    }
    let read = "SELECT s.snapshot_id,s.items,s.allocations,s.settlements,c.stream_id,c.timeline,c.through_lsn::text,
         CASE WHEN c.snapshot_id IS NOT NULL THEN
            p.covered_from<c.cutoff AND c.through_lsn<=p.applied_lsn
            AND (c.expires_at IS NULL OR c.expires_at>clock_timestamp()) END AS valid
         FROM finance_snapshot s
         LEFT JOIN finance_history_cutoff c USING(org_id,cutoff,snapshot_id)
         LEFT JOIN finance_history_progress p USING (org_id,stream_id,timeline)
         WHERE s.org_id=$1 AND s.cutoff=$2";
    let mut saved: Option<Snapshot> = sqlx::query_as(read)
        .bind(org)
        .bind(cutoff)
        .fetch_optional(&mut *conn)
        .await?;
    if saved.is_none() {
        crate::history::issue(conn, org, cutoff).await?;
        saved = sqlx::query_as(read)
            .bind(org)
            .bind(cutoff)
            .fetch_optional(conn)
            .await?;
    }
    saved
        .filter(|snapshot| {
            snapshot.projected.stream_id.is_none() || snapshot.projected.valid == Some(true)
        })
        .ok_or_else(|| Error::invalid("HISTORY_NOT_COVERED"))
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) struct OpenItemsAggregate {
    operation: AggregateOperation,
    field: OpenAmount,
    #[serde(default)]
    include_record: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AggregateOperation {
    Sum,
    Count,
    Min,
    Max,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OpenAmount {
    OriginalMinor,
    AppliedMinor,
    UnappliedMinor,
}

impl OpenItemsAggregate {
    fn select(self) -> String {
        use AggregateOperation::*;
        let field = match self.field {
            OpenAmount::OriginalMinor => "original_minor",
            OpenAmount::AppliedMinor => "applied_minor",
            OpenAmount::UnappliedMinor => "unapplied_minor",
        };
        let value = format!("(data->>'{field}')::numeric");
        if self.include_record {
            return format!("WITH matched AS (SELECT id,data,{value} AS amount FROM ");
        }
        let expression = match self.operation {
            Sum => format!("coalesce(sum({value}), 0)"),
            Count => "count(*)".into(),
            Min => format!("min({value})"),
            Max => format!("max({value})"),
        };
        format!(
            "SELECT jsonb_build_object('currency','CNY','item_count',count(*),'value',({expression})::text) FROM "
        )
    }

    fn finish(self, query: &mut QueryBuilder<'_, Postgres>) {
        if !self.include_record {
            return;
        }
        let extreme = match self.operation {
            AggregateOperation::Min => "min",
            AggregateOperation::Max => "max",
            _ => unreachable!("validated extreme operation"),
        };
        query.push(format!(
            "), summary AS (SELECT count(*) AS item_count,{extreme}(amount) AS value FROM matched)
             SELECT jsonb_build_object(
                 'currency','CNY','item_count',summary.item_count,'value',summary.value::text,
                 'record',(SELECT jsonb_build_object(
                     'item_id',id,'doc_id',data->'doc_id','posting_id',data->'posting_id',
                     'partner_id',data->'partner_id','book',data->'book','direction',data->'direction',
                     'currency',data->'currency','due_on',data->'due_on',
                     'unapplied_minor',data->'unapplied_minor','value',amount::text,
                     'tied_count',count(*) OVER ())
                 FROM matched WHERE amount=summary.value ORDER BY id LIMIT 1)
             ) FROM summary"
        ));
    }
}

pub async fn resource(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    resource: Resource,
    id: Option<Uuid>,
    params: Params,
) -> Result<Value> {
    read_resource(app, conn, actor, resource, id, params, None).await
}

pub(crate) async fn aggregate_open_items(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    params: Params,
    aggregate: OpenItemsAggregate,
) -> Result<Value> {
    if params.contains_key("limit")
        || params.contains_key("cursor")
        || !params.contains_key("direction")
        || aggregate.include_record
            && !matches!(
                aggregate.operation,
                AggregateOperation::Min | AggregateOperation::Max
            )
    {
        return Err(Error::bad("INVALID_FILTER"));
    }
    read_resource(
        app,
        conn,
        actor,
        Resource::Open,
        None,
        params,
        Some(aggregate),
    )
    .await
}

async fn read_resource(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    resource: Resource,
    id: Option<Uuid>,
    mut params: Params,
    aggregate: Option<OpenItemsAggregate>,
) -> Result<Value> {
    actor.require(resource.read_roles())?;
    let detail = id.is_some();
    let cutoff: Option<DateTime<Utc>> = if matches!(resource, Resource::Open | Resource::Allocation)
        || detail && matches!(resource, Resource::Settlement)
    {
        take(&mut params, "as_of")?
    } else {
        None
    };
    let channel = if detail && matches!(resource, Resource::Instruction) {
        take(&mut params, "include_channel")?.unwrap_or(false)
    } else {
        false
    };
    let limit = if detail { 1 } else { limit(&mut params)? };
    let cursor = if detail {
        None
    } else {
        params.remove("cursor")
    };
    if !detail && matches!(resource, Resource::Settlement) {
        params
            .entry("status".into())
            .or_insert_with(|| "posted".into());
    }
    if detail && !params.is_empty() {
        return Err(Error::bad("INVALID_FILTER"));
    }
    if !detail
        && matches!(resource, Resource::Allocation)
        && params
            .keys()
            .filter(|k| k.as_str() == "item_id" || k.as_str() == "settlement_id")
            .count()
            != 1
    {
        return Err(Error::bad("ALLOCATION_REFERENCE_REQUIRED"));
    }
    for (key, value) in &params {
        resource.field(key, value)?;
    }
    let historical = match cutoff {
        Some(cutoff) => Some(snapshot(conn, actor.org, cutoff).await?),
        None => None,
    };
    let scope = json!([
        resource,
        actor.org,
        actor.id,
        params,
        cutoff,
        historical.as_ref().map(|s| s.snapshot_id)
    ]);
    let after: Option<Uuid> = decode(app, &scope, cursor)?;
    let current_allocation = matches!(resource, Resource::Allocation) && historical.is_none();
    let mut query = QueryBuilder::<Postgres>::new(if current_allocation {
        "SELECT a.id,a.data || jsonb_build_object('reversed_by_allocation_id',
            (SELECT rev.id FROM allocation rev
             WHERE rev.org_id=a.org_id AND rev.reverses_allocation_id=a.id)) FROM "
            .into()
    } else {
        aggregate.map_or_else(|| "SELECT id,data FROM ".into(), OpenItemsAggregate::select)
    });
    if let Some(Snapshot {
        projected:
            Projection {
                stream_id: Some(stream),
                timeline: Some(timeline),
                through_lsn: Some(position),
                ..
            },
        ..
    }) = &historical
    {
        query
            .push(match resource {
                Resource::Open => "finance_history_open_rows(",
                Resource::Allocation => "finance_history_allocation_rows(",
                Resource::Settlement => "finance_history_settlement_rows(",
                _ => return Err(Error::bad("INVALID_FILTER")),
            })
            .push_bind(actor.org)
            .push(",")
            .push_bind(stream)
            .push(",")
            .push_bind(timeline)
            .push(",")
            .push_bind(cutoff)
            .push(",")
            .push_bind(position)
            .push("::text::pg_lsn) WHERE true");
    } else if let Some(ref data) = historical {
        let (key, entries) = match resource {
            Resource::Open => ("item_id", &data.items),
            Resource::Allocation => ("allocation_id", &data.allocations),
            Resource::Settlement => (
                "settlement_id",
                data.settlements
                    .as_ref()
                    .ok_or_else(|| Error::invalid("HISTORY_NOT_COVERED"))?,
            ),
            _ => return Err(Error::bad("INVALID_FILTER")),
        };
        query
            .push("(SELECT (data->>")
            .push_bind(key)
            .push(")::uuid AS id,data FROM jsonb_array_elements(")
            .push_bind(entries)
            .push(") AS e(data)) q WHERE true");
    } else {
        query.push(resource.view());
        if current_allocation {
            query.push(" a");
        }
        query.push(" WHERE org_id=").push_bind(actor.org);
    }
    if let Some(id) = id {
        query.push(" AND id=").push_bind(id);
    }
    if let Some(after) = after {
        query.push(" AND id>").push_bind(after);
    }
    for (key, val) in &params {
        match key.as_str() {
            "posting_id" | "partner_id" | "line_id"
                if historical.is_none() && matches!(resource, Resource::Open) =>
            {
                let source = match key.as_str() {
                    "posting_id" => "open_item WHERE posting_id=",
                    "line_id" => "open_item WHERE line_id=",
                    _ => "clearing_item WHERE partner_id=",
                };
                query
                    .push(" AND id IN (SELECT id FROM ")
                    .push(source)
                    .push_bind(Uuid::parse_str(val).expect("validated UUID"))
                    .push(" AND org_id=")
                    .push_bind(actor.org)
                    .push(")");
            }
            "settlement_id" if matches!(resource, Resource::Allocation) => {
                let item = Uuid::parse_str(val).expect("validated UUID").to_string();
                query
                    .push(" AND ((data->'debit'->>'kind'='settlement' AND data->>'debit_item_id'=")
                    .push_bind(item.clone())
                    .push(") OR (data->'credit'->>'kind'='settlement' AND data->>'credit_item_id'=")
                    .push_bind(item)
                    .push("))");
            }
            "item_id" if matches!(resource, Resource::Allocation) => {
                let item = Uuid::parse_str(val).expect("validated UUID").to_string();
                query
                    .push(" AND (data->>'debit_item_id'=")
                    .push_bind(item.clone())
                    .push(" OR data->>'credit_item_id'=")
                    .push_bind(item)
                    .push(")");
            }
            "due_on" if val == "undated" => {
                query.push(" AND data->>'due_on' IS NULL");
            }
            "outstanding" => {
                query
                    .push(" AND ((data->>'unapplied_minor')::numeric > 0)=")
                    .push_bind(val == "true");
            }
            "pending_my_approval" if val == "true" => {
                actor.require(&["approver"])?;
                query
                    .push(" AND data->>'status'='draft' AND data->>'requested_by'<>")
                    .push_bind(actor.id.to_string());
            }
            "pending_my_approval" => (),
            "role" => {
                query.push(" AND (data->'roles') ? ").push_bind(val);
            }
            _ => {
                let value = match Uuid::parse_str(val) {
                    Ok(id) => id.to_string(),
                    Err(_) => val.clone(),
                };
                query
                    .push(" AND data->>")
                    .push_bind(key)
                    .push("=")
                    .push_bind(value);
            }
        };
    }
    let mut response = if let Some(aggregate) = aggregate {
        aggregate.finish(&mut query);
        let summary: Value = query.build_query_scalar().fetch_one(&mut *conn).await?;
        json!({"summary":summary,"read_at":Utc::now()})
    } else {
        query
            .push(" ORDER BY id LIMIT ")
            .push_bind(if detail { 1 } else { limit + 1 });
        let rows: Vec<(Uuid, Value)> = query.build_query_as().fetch_all(&mut *conn).await?;
        let more = rows.len() > limit as usize;
        let mut items = Vec::with_capacity(rows.len());
        let mut last = None;
        for (id, mut data) in rows.into_iter().take(limit as usize) {
            enrich(
                app,
                conn,
                actor,
                resource,
                detail.then_some(id),
                channel,
                &mut data,
            )
            .await?;
            last = Some(id);
            items.push(data);
        }
        if matches!(resource, Resource::Open) && cutoff.is_none() {
            enrich_posting_partners(app, actor.org, &mut items).await;
        }
        if detail {
            missing(items.pop())?
        } else {
            json!({"items":items,"next_cursor":last.filter(|_|more).map(|id|encode(app,scope,id.to_string())),"read_at":Utc::now()})
        }
    };
    if historical.is_some() || matches!(resource, Resource::Open | Resource::Allocation) {
        response["mode"] = json!(if historical.is_some() {
            "historical"
        } else {
            "realtime"
        });
        if let (Some(snapshot), Some(cutoff)) = (historical, cutoff) {
            response["snapshot_id"] = json!(snapshot.snapshot_id);
            response["cutoff"] = json!(cutoff);
        }
    }
    Ok(response)
}

async fn enrich_posting_partners(app: &App, org: Uuid, items: &mut [Value]) {
    let Some(channel) = &app.psi else {
        return;
    };
    let posting_ids: BTreeSet<_> = items
        .iter()
        .filter_map(|item| item["posting_id"].as_str())
        .collect();
    if posting_ids.is_empty() {
        return;
    }
    let mut client =
        crate::psi::trade_reconciliation_service_client::TradeReconciliationServiceClient::new(
            channel.clone(),
        );
    let request = crate::psi::ResolvePostingPartnersRequest {
        org_id: org.to_string(),
        posting_ids: posting_ids.into_iter().map(str::to_owned).collect(),
    };
    let Ok(Ok(response)) = tokio::time::timeout(
        Duration::from_millis(750),
        client.resolve_posting_partners(request),
    )
    .await
    else {
        return;
    };
    let partners: BTreeMap<_, _> = response
        .into_inner()
        .items
        .into_iter()
        .map(|item| {
            (
                (item.posting_id, item.partner_id),
                (item.partner_name, item.doc_no),
            )
        })
        .collect();
    for item in items {
        if let (Some(posting), Some(partner)) =
            (item["posting_id"].as_str(), item["partner_id"].as_str())
            && let Some((name, doc_no)) = partners.get(&(posting.to_owned(), partner.to_owned()))
        {
            item["partner_name"] = json!(name);
            item["doc_no"] = json!(doc_no);
        }
    }
}

/// Capture both read models from one PostgreSQL statement snapshot.
pub async fn issue_snapshot(db: &PgPool, org: Uuid) -> anyhow::Result<Value> {
    issue_snapshot_at(db, org, None).await
}

pub async fn issue_snapshot_at(
    db: &PgPool,
    org: Uuid,
    cutoff: Option<DateTime<Utc>>,
) -> anyhow::Result<Value> {
    if let Some(cutoff) = cutoff {
        let now = Utc::now();
        anyhow::ensure!(cutoff > now, "snapshot cutoff must be in the future");
        anyhow::ensure!(
            cutoff.timestamp_subsec_nanos().is_multiple_of(1_000),
            "snapshot cutoff must use PostgreSQL microsecond precision"
        );
        let wait = cutoff - now - chrono::Duration::milliseconds(500);
        tokio::time::sleep(wait.to_std().unwrap_or_default()).await;
    }
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE clearing_item, open_item, allocation, settlement IN SHARE MODE NOWAIT")
        .execute(&mut *tx)
        .await?;
    if let Some(cutoff) = cutoff {
        // Writers remain excluded from lock acquisition until the captured rows commit.
        let locked_at: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *tx)
            .await?;
        anyhow::ensure!(
            locked_at < cutoff && cutoff - locked_at <= chrono::Duration::seconds(1),
            "snapshot locks were not acquired within one second before the cutoff"
        );
        sqlx::query("SELECT pg_sleep_until($1)")
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
    }
    let (snapshot_id,cutoff): (Uuid,DateTime<Utc>) = sqlx::query_as("INSERT INTO finance_snapshot
        (org_id,snapshot_id,cutoff,items,allocations,settlements) SELECT $1,$2,coalesce($3::timestamptz,statement_timestamp()),
            coalesce((SELECT jsonb_agg(data - 'held_minor' - 'available_minor' - 'version' ORDER BY id)
                      FROM finance_open_read WHERE org_id=$1),'[]'),
            coalesce((SELECT jsonb_agg(data ORDER BY id) FROM finance_allocation_read WHERE org_id=$1),'[]'),
            coalesce((SELECT jsonb_agg(data - ARRAY['bank_reference','evidence_ref','reviewed_by','registered_by',
                            'available_minor','version','in_transit'] ORDER BY id)
                      FROM finance_settlement_read WHERE org_id=$1 AND data->>'status'='posted'),'[]')
        RETURNING snapshot_id,cutoff")
        .bind(org).bind(Uuid::now_v7()).bind(cutoff).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"snapshot_id":snapshot_id,"cutoff":cutoff}))
}

pub async fn bank_match(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<Value> {
    actor.require(&["reconciler"])?;
    missing(sqlx::query_scalar("SELECT jsonb_build_object('bank_flow_id',f.id,'bank_account_id',f.bank_account_id,
        'bank_reference',f.bank_reference,'bank_business_date',f.bank_business_date,'currency',f.currency,
        'actual_minor',f.signed_minor::text,'matched_minor',f.signed_minor::text,'evidence_ref',f.evidence_ref,
        'lines',(SELECT jsonb_agg((to_jsonb(l)-'org_id'-'id')||jsonb_build_object('signed_minor',l.signed_minor::text) ORDER BY l.id)
        FROM bank_match_line l WHERE l.org_id=f.org_id AND l.bank_flow_id=f.id))
        FROM bank_flow f WHERE f.org_id=$1 AND f.id=$2 AND f.purpose='channel_batch'")
        .bind(actor.org).bind(id).fetch_optional(conn).await?)
}

pub async fn request_audit(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    params: Params,
) -> Result<Value> {
    actor.require(&["admin"])?;
    if !params.is_empty() {
        return Err(Error::bad("INVALID_FILTER"));
    }
    missing(sqlx::query_scalar("SELECT jsonb_build_object(
          'request_id',a.id,'org_id',a.org_id,'actor_member_id',a.actor_member_id,
          'account_subject',m.subject,'account_issuer',m.issuer,'action',a.action,
          'subject_id',a.subject_id,'http_status',a.details->'http_status',
          'outcome',coalesce(a.details->>'outcome','OK'),'occurred_at',a.occurred_at)
        FROM finance_audit a LEFT JOIN finance_member m ON (m.org_id,m.id)=(a.org_id,a.actor_member_id)
        WHERE a.id=$1 AND a.org_id=$2 AND a.details ? 'http_status'
          AND a.action IN ('instruction.read','member.create','member.roles','member.status')")
        .bind(id).bind(actor.org).fetch_optional(conn).await?)
}

pub async fn member_audit(
    app: &App,
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    mut params: Params,
) -> Result<Value> {
    actor.require(&["admin"])?;
    crate::membership::member(conn, actor.org, id).await?;
    let limit = limit(&mut params)?;
    let cursor = params.remove("cursor");
    if !params.is_empty() {
        return Err(Error::bad("INVALID_FILTER"));
    }
    let scope = json!(["member_audit", actor.org, actor.id, id]);
    let after: Option<String> = decode(app, &scope, cursor)?;
    let (timestamp, uuid) = if let Some(after) = after {
        let (time, id) = after
            .split_once('|')
            .ok_or_else(|| Error::bad("INVALID_CURSOR"))?;
        (
            Some(
                time.parse::<DateTime<Utc>>()
                    .map_err(|_| Error::bad("INVALID_CURSOR"))?,
            ),
            Some(
                id.parse::<Uuid>()
                    .map_err(|_| Error::bad("INVALID_CURSOR"))?,
            ),
        )
    } else {
        (None, None)
    };
    let rows: Vec<(Uuid,DateTime<Utc>,Value)> = sqlx::query_as("SELECT id,occurred_at,jsonb_build_object(
          'audit_id',id,'action',action,'actor_member_id',actor_member_id,'occurred_at',occurred_at,
          'correlation_id',details->>'correlation_id','reason',details->>'reason','before',details->'before','after',details->'after')
        FROM finance_audit WHERE org_id=$1 AND subject_id=$2 AND action IN ('member.create','member.roles','member.status')
          AND ($3::timestamptz IS NULL OR (occurred_at,id)<($3,$4)) ORDER BY occurred_at DESC,id DESC LIMIT $5")
        .bind(actor.org).bind(id).bind(timestamp).bind(uuid).bind(limit+1).fetch_all(conn).await?;
    let next = rows.get(limit as usize).map(|_| {
        let (id, at, _) = &rows[limit as usize - 1];
        encode(app, scope, format!("{}|{id}", at.to_rfc3339()))
    });
    Ok(
        json!({"items":rows.into_iter().take(limit as usize).map(|(_,_,data)|data).collect::<Vec<_>>(),
        "next_cursor":next,"read_at":Utc::now()}),
    )
}
