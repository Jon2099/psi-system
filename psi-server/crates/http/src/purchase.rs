use super::{App, Error, RequestIds, selected_org};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::purchase::{self, Command, Create};
use psi_grpc::User;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

impl From<purchase::Error> for Error {
    fn from(err: purchase::Error) -> Self {
        match err {
            purchase::Error::ReversalDependency(refs) => Self::ReversalDependency(refs),
            purchase::Error::AlreadyReversed(id) => Self::AlreadyReversed(id),
            purchase::Error::CommandReceiptExpired => Self::CommandReceiptExpired,
            purchase::Error::ReportExpired => Self::ReportExpired,
            purchase::Error::ReportRange => Self::ReportRange,
            purchase::Error::RateLimited => Self::RateLimited,
            purchase::Error::RecallIncomplete => Self::RecallIncomplete,
            purchase::Error::RecallEvidenceChanged => Self::RecallEvidenceChanged,
            purchase::Error::ReturnExceeded => Self::ReturnExceeded,
            purchase::Error::Insufficient => Self::Insufficient,
            purchase::Error::ReservationMismatch => Self::ReservationMismatch,
            purchase::Error::LotRecalled(line, lot) => Self::LotRecalled(line, lot),
            purchase::Error::LotExpired(line, lot) => Self::LotExpired(line, lot),
            purchase::Error::Frozen => Self::Frozen,
            purchase::Error::ReceiptFrozen(lines) => Self::ReceiptFrozen(lines),
            purchase::Error::InspectionQtyExceeded => Self::InspectionQtyExceeded,
            purchase::Error::InspectionTimeInFuture => Self::InspectionTimeInFuture,
            purchase::Error::SerialConflict => Self::SerialConflict,
            purchase::Error::Invalid => Self::Semantic,
            purchase::Error::Denied => Self::Denied,
            purchase::Error::MemberVersion(v) => Self::MemberVersion(v),
            purchase::Error::MemberExists => Self::MemberExists,
            purchase::Error::SubjectUnavailable => Self::Unavailable,
            purchase::Error::Hidden => Self::Hidden,
            purchase::Error::WarehouseScopeUnavailable => Self::WarehouseScopeUnavailable,
            purchase::Error::Conflict => Self::Conflict,
            purchase::Error::Version => Self::Version,
            purchase::Error::State => Self::State,
            purchase::Error::CatalogCodeDuplicate => Self::CatalogCodeDuplicate,
            purchase::Error::CatalogStructureLocked => Self::CatalogStructureLocked,
            purchase::Error::WarehouseInUse => Self::WarehouseInUse,
            purchase::Error::WarehouseTimezoneInvalid => Self::WarehouseTimezoneInvalid,
            purchase::Error::Database(err) => err.into(),
        }
    }
}

pub(super) fn command<'a>(
    headers: &'a HeaderMap,
    user: &'a User,
    ids: &'a RequestIds,
) -> Result<Command<'a>, Error> {
    let key = headers
        .get("idempotency-key")
        .and_then(|s| s.to_str().ok())
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or(Error::Invalid)?;
    Ok(Command {
        org: selected_org(headers, user)?,
        subject: user.sub,
        issuer: &user.iss,
        key,
        request_id: &ids.id,
        correlation_id: ids.correlation.as_deref(),
    })
}

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    json: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    let value = purchase::create(&app.db, cmd, json.map_err(|_| Error::Invalid)?.0).await?;
    Ok((StatusCode::CREATED, Json(value)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirm {
    expected_version: i64,
}

pub(super) async fn confirm(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    json: Result<Json<Confirm>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let value = purchase::confirm(
        &app.db,
        cmd,
        id,
        json.map_err(|_| Error::Invalid)?.expected_version,
    )
    .await?;
    Ok(Json(value))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filters {
    warehouse_id: Option<Uuid>,
    status: Option<String>,
    partner_id: Option<Uuid>,
    doc_no: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Summary {
    id: Uuid,
    doc_no: String,
    status: String,
    version: i64,
    partner_id: Uuid,
    partner_name: String,
    business_date: chrono::NaiveDate,
    due_on: chrono::NaiveDate,
    complete: bool,
    active: bool,
    can_edit: bool,
    can_allocate: bool,
    can_cancel: bool,
    can_close: bool,
    can_reopen: bool,
    fulfillment_status: Option<String>,
    source_refs: Value,
}
impl Summary {
    fn summary(&self, kind: OrderKind) -> Value {
        let mut actions = if self.complete && self.active && self.can_edit && self.status == "draft"
        {
            vec![match kind {
                OrderKind::Purchase => "purchase.confirm",
                OrderKind::Sales => "sales.confirm",
            }]
        } else if self.can_edit && self.status == "confirmed" && self.can_allocate {
            vec!["reservation.allocate"]
        } else {
            vec![]
        };
        if self.complete
            && self.active
            && self.can_edit
            && self.can_cancel
            && matches!(self.status.as_str(), "draft" | "confirmed")
        {
            actions.push("order.cancel");
        }
        if self.can_edit && self.status == "confirmed" && self.can_close {
            actions.push("order.close_remainder")
        }
        if matches!(self.status.as_str(), "confirmed" | "closed") && self.can_reopen {
            actions.push("order.reopen")
        }
        let mut summary = serde_json::json!({"id":self.id,"kind":kind.resource(),"doc_no":self.doc_no,"status":self.status,"version":self.version,
            "allowed_actions":actions,"source_refs":self.source_refs,"coverage":if self.complete{"full"}else{"partial"}});
        if let Some(status) = &self.fulfillment_status {
            summary["fulfillment_status"] = serde_json::json!(status);
        }
        summary
    }
}
pub(super) use psi_application::order::Kind as OrderKind;

pub(super) async fn change(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension((kind, action)): Extension<(OrderKind, psi_application::order::Action)>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<psi_application::order::Change>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    Ok(Json(
        psi_application::order::change(
            &app.db,
            cmd,
            kind,
            id,
            action,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
pub(super) async fn reader<'a>(
    app: &'a App,
    user: &User,
    org: Uuid,
    roles: &[&str],
) -> Result<(sqlx::Transaction<'a, sqlx::Postgres>, Uuid), Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let member = sqlx::query_scalar(
        "SELECT m.id FROM member m WHERE m.org_id=$1 AND m.issuer=$2 AND m.subject=$3 AND m.enabled
        AND EXISTS(SELECT 1 FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id)
          AND r.role_code=ANY($4))",
    )
    .bind(org)
    .bind(&user.iss)
    .bind(user.sub.to_string())
    .bind(roles)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Denied)?;
    Ok((tx, member))
}
impl Filters {
    async fn fetch(
        &self,
        db: &mut sqlx::PgConnection,
        org: Uuid,
        member: Uuid,
        kind: OrderKind,
        range: (Option<Uuid>, Option<Uuid>),
        limit: i64,
    ) -> Result<Vec<Summary>, Error> {
        Ok(sqlx::query_as(match kind {
            OrderKind::Purchase => include_str!("../sql/purchase_orders.sql"),
            OrderKind::Sales => include_str!("../sql/sales_orders.sql"),
        })
        .bind(org)
        .bind(member)
        .bind(self.warehouse_id)
        .bind(&self.status)
        .bind(self.partner_id)
        .bind(&self.doc_no)
        .bind(range.0)
        .bind(range.1)
        .bind(limit)
        .fetch_all(db)
        .await?)
    }
}

pub(super) async fn list(
    Extension(kind): Extension<OrderKind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<axum::extract::Query<Filters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let mut filters = query.map_err(|_| Error::Invalid)?.0;
    if filters
        .status
        .as_deref()
        .is_some_and(|s| !matches!(s, "confirmed" | "draft" | "closed" | "cancelled"))
    {
        return Err(Error::Invalid);
    }
    let binding = serde_json::json!([
        match kind {
            OrderKind::Purchase => "purchase-orders",
            OrderKind::Sales => "sales-orders",
        },
        filters.warehouse_id,
        filters.partner_id,
        filters.status,
        filters.doc_no
    ])
    .to_string();
    let (limit, after, scope) = super::page_start(
        &app,
        &user,
        &binding,
        Some(org),
        super::Page {
            limit: filters.limit,
            cursor: filters.cursor.take(),
        },
    )?;
    let (mut tx, member) = reader(&app, &user, org, kind.roles()).await?;
    let mut rows = filters
        .fetch(&mut tx, org, member, kind, (after, None), limit + 1)
        .await?;
    tx.commit().await?;
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last()
            .map(|r| super::cursor::encode(&app.cursor_key, scope, r.id))
    } else {
        None
    };
    Ok(Json(
        serde_json::json!({"items":rows.iter().map(|s|s.summary(kind)).collect::<Vec<_>>(),"next_cursor":next,"read_at":chrono::Utc::now()}),
    ))
}

pub(super) async fn detail(
    Extension(kind): Extension<OrderKind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Json<Value>, Error> {
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(Error::Invalid);
    }
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = reader(&app, &user, org, kind.roles()).await?;
    let head = Filters::default()
        .fetch(&mut tx, org, member, kind, (None, Some(id)), 1)
        .await?
        .pop()
        .ok_or(Error::Hidden)?;
    let lines: Vec<Value> = sqlx::query_scalar(match kind {
        OrderKind::Purchase => include_str!("../sql/purchase_order_lines.sql"),
        OrderKind::Sales => include_str!("../sql/sales_order_lines.sql"),
    })
    .bind(org)
    .bind(member)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let processing = if matches!(kind, OrderKind::Purchase) && head.complete {
        processing_history(
            &mut tx,
            org,
            id,
            member,
            "purchase_order",
            &["purchase.confirm"],
        )
        .await?
    } else {
        Vec::new()
    };
    tx.commit().await?;
    let mut value = head.summary(kind);
    let fields = value.as_object_mut().expect("order summary object");
    fields.insert("partner_id".into(), head.partner_id.to_string().into());
    fields.insert("partner_name".into(), head.partner_name.into());
    fields.insert(
        "business_date".into(),
        head.business_date.to_string().into(),
    );
    fields.insert("due_on".into(), head.due_on.to_string().into());
    fields.insert("currency".into(), "CNY".into());
    fields.insert("lines".into(), Value::Array(lines));
    if !processing.is_empty() {
        fields.insert("processing_history".into(), Value::Array(processing));
    }
    Ok(Json(value))
}

pub(super) async fn processing_history(
    db: &mut sqlx::PgConnection,
    org: Uuid,
    document: Uuid,
    viewer: Uuid,
    resource: &str,
    actions: &[&str],
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'action', action, 'actor_member_id', actor_ref,
            'actor_is_self', actor_ref = $4, 'occurred_at', occurred_at, 'request_id', request_id)
        FROM audit_event
        WHERE org_id=$1 AND resource_type=$2 AND resource_id=$3
          AND action=ANY($5) AND result='succeeded'
        ORDER BY occurred_at, id",
    )
    .bind(org)
    .bind(resource)
    .bind(document)
    .bind(viewer.to_string())
    .bind(actions)
    .fetch_all(db)
    .await?)
}
