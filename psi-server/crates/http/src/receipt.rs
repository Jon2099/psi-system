use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::receipt;
use psi_grpc::User;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Transfer,
    Count,
    Loss,
    Receipt,
    Shipment,
    Return(psi_application::returns::Kind),
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Transfer => "transfer_dispatch",
            Self::Count => "count_adjust",
            Self::Loss => "loss",
            Self::Receipt => "receipt",
            Self::Shipment => "shipment",
            Self::Return(kind) => kind.name(),
        }
    }
    fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Transfer | Self::Count | Self::Loss => {
                &["warehouse_operator", "warehouse_supervisor"]
            }
            Self::Receipt => READ_ROLES,
            Self::Return(psi_application::returns::Kind::Sales) => &[
                "salesperson",
                "warehouse_operator",
                "warehouse_supervisor",
                "quality_inspector",
                "quality_supervisor",
            ],
            Self::Return(psi_application::returns::Kind::Purchase) => {
                &["purchaser", "warehouse_operator", "warehouse_supervisor"]
            }
            Self::Shipment => &["salesperson", "warehouse_operator", "warehouse_supervisor"],
        }
    }
}
const READ_ROLES: &[&str] = &[
    "purchaser",
    "warehouse_operator",
    "warehouse_supervisor",
    "quality_inspector",
    "quality_supervisor",
];

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<receipt::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    let reply = receipt::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?;
    Ok((StatusCode::CREATED, Json(reply)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Version {
    pub(super) expected_version: i64,
}

pub(super) async fn post(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    let reply = receipt::post(
        &app.db,
        cmd,
        id,
        body.map_err(|_| Error::Invalid)?.expected_version,
    )
    .await?;
    Ok(Json(reply))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    status: Option<String>,
    warehouse_id: Option<Uuid>,
    source_id: Option<Uuid>,
    doc_no: Option<String>,
    posting_id: Option<Uuid>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(sqlx::FromRow, serde::Serialize)]
struct Row {
    id: Uuid,
    #[serde(flatten)]
    summary: Value,
}
impl Filter {
    async fn fetch(
        &self,
        db: &mut sqlx::PgConnection,
        org: Uuid,
        member: Uuid,
        kind: Kind,
        range: (Option<Uuid>, Option<Uuid>),
        limit: i64,
    ) -> Result<Vec<Row>, Error> {
        let query = sqlx::query_as(match kind {
            Kind::Transfer => include_str!("../sql/transfers.sql"),
            Kind::Count => include_str!("../sql/counts.sql"),
            Kind::Loss => include_str!("../sql/losses.sql"),
            Kind::Receipt => include_str!("../sql/receipts.sql"),
            Kind::Shipment => include_str!("../sql/shipments.sql"),
            Kind::Return(_) => include_str!("../sql/returns.sql"),
        })
        .bind(org)
        .bind(member)
        .bind(&self.status)
        .bind(self.warehouse_id)
        .bind(self.source_id)
        .bind(range.0)
        .bind(range.1)
        .bind(limit)
        .bind(&self.doc_no)
        .bind(kind.name());
        let query = if matches!(kind, Kind::Receipt) {
            query.bind(self.posting_id)
        } else {
            query
        };
        Ok(query.fetch_all(db).await?)
    }
}
pub(super) async fn list(
    Extension(kind): Extension<Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<axum::extract::Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let mut filter = query.map_err(|_| Error::Invalid)?.0;
    if (!matches!(kind, Kind::Receipt) && filter.posting_id.is_some())
        || (matches!(kind, Kind::Loss | Kind::Count | Kind::Transfer) && filter.source_id.is_some())
        || filter.status.as_deref().is_some_and(|s| {
            !(matches!(s, "draft" | "posted" | "cancelled")
                || matches!(kind, Kind::Loss | Kind::Count)
                    && matches!(s, "submitted" | "approved")
                || matches!(kind, Kind::Transfer)
                    && matches!(s, "in_transit" | "completed" | "reversed")
                || matches!(kind, Kind::Count) && s == "completed_no_adjustment")
        })
    {
        return Err(Error::Invalid);
    }
    let mut binding = vec![
        serde_json::json!(match kind {
            Kind::Transfer => "transfers",
            Kind::Count => "counts",
            Kind::Loss => "losses",
            Kind::Receipt => "receipts",
            Kind::Shipment => "shipments",
            Kind::Return(kind) => kind.name(),
        }),
        serde_json::json!(filter.status),
        serde_json::json!(filter.warehouse_id),
        serde_json::json!(filter.source_id),
        serde_json::json!(filter.doc_no),
    ];
    if let Some(posting_id) = filter.posting_id {
        binding.push(serde_json::json!(posting_id));
    }
    let binding = serde_json::Value::Array(binding).to_string();
    let (limit, after, scope) = super::page_start(
        &app,
        &user,
        &binding,
        Some(org),
        super::Page {
            limit: filter.limit,
            cursor: filter.cursor.take(),
        },
    )?;
    let (mut tx, member) = super::purchase::reader(&app, &user, org, kind.roles()).await?;
    let rows = filter
        .fetch(&mut tx, org, member, kind, (after, None), limit + 1)
        .await?;
    tx.commit().await?;
    Ok(super::page_response(&app, rows, limit, scope, |r| r.id))
}
pub(super) async fn detail(
    Extension(kind): Extension<Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Json<Value>, Error> {
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(Error::Invalid);
    }
    let org = super::selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = super::purchase::reader(&app, &user, org, kind.roles()).await?;
    let row = Filter::default()
        .fetch(&mut tx, org, member, kind, (None, Some(id)), 1)
        .await?
        .pop()
        .ok_or(Error::Hidden)?;
    let lines: Vec<Value> = sqlx::query_scalar(match kind {
        Kind::Transfer => include_str!("../sql/transfer_lines.sql"),
        Kind::Count => include_str!("../sql/count_lines.sql"),
        Kind::Loss => include_str!("../sql/loss_lines.sql"),
        Kind::Receipt => concat!(
            include_str!("../sql/receipt_lines.sql"),
            include_str!("../sql/source_return_quantity.sql")
        ),
        Kind::Shipment => concat!(
            include_str!("../sql/shipment_lines.sql"),
            include_str!("../sql/source_return_quantity.sql")
        ),
        Kind::Return(_) => include_str!("../sql/return_lines.sql"),
    })
    .bind(org)
    .bind(member)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let mut summary = row.summary;
    if matches!(kind, Kind::Count) {
        let scopes: Vec<Value> = sqlx::query_scalar(include_str!("../sql/count_scopes.sql"))
            .bind(org)
            .bind(member)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        summary["scopes"] = Value::Array(scopes);
        if summary["coverage"] == "full" {
            let history: Vec<Value> = sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('version',doc_version,'action',action,'from_status',from_status,'to_status',to_status,'actor_id',actor_id,'occurred_at',occurred_at,'reason',reason)) FROM stock_doc_approval_history WHERE org_id=$1 AND doc_id=$2 ORDER BY doc_version")
                .bind(org).bind(id).fetch_all(&mut *tx).await?;
            summary["approval_history"] = Value::Array(history);
        }
    }
    if matches!(kind, Kind::Loss) && summary["coverage"] == "full" {
        let history: Vec<Value> = sqlx::query_scalar(include_str!("../sql/loss_history.sql"))
            .bind(org)
            .bind(member)
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        summary["approval_history"] = Value::Array(history);
    }
    if matches!(kind, Kind::Receipt) && summary["coverage"] == "full" {
        let history = super::purchase::processing_history(
            &mut tx,
            org,
            id,
            member,
            "stock_doc",
            &["receipt.create", "receipt.post"],
        )
        .await?;
        if !history.is_empty() {
            summary["processing_history"] = Value::Array(history);
        }
    }
    tx.commit().await?;
    summary["id"] = id.to_string().into();
    summary["lines"] = Value::Array(lines);
    Ok(Json(summary))
}
