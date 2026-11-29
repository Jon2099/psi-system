use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
};
use psi_application::{
    lot,
    trace_export::{LOT_SQL, ROWS_SQL, TraceRow},
};
use psi_grpc::User;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    sku_id: Uuid,
    q: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(sqlx::FromRow, serde::Serialize)]
struct Batch {
    id: Uuid,
    code: String,
    name: String,
}

pub(super) async fn list(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<axum::extract::Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let filter = query.map_err(|_| Error::Invalid)?.0;
    let key = filter.q.as_deref().unwrap_or_default().trim();
    if key.chars().count() > 128 {
        return Err(Error::Invalid);
    }
    let binding = json!(["receipt.lots", filter.sku_id, key]).to_string();
    let (limit, after, scope) = super::page_start(
        &app,
        &user,
        &binding,
        Some(org),
        super::Page {
            limit: filter.limit,
            cursor: filter.cursor,
        },
    )?;
    let (mut tx, member) =
        super::purchase::reader(&app, &user, org, &["warehouse_operator"]).await?;
    let batches = sqlx::query_as::<_, Batch>(
        "SELECT l.id, l.internal_no AS code, s.name
        FROM lot l JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        WHERE l.org_id=$1 AND l.sku_id=$3 AND l.tracking_mode='lot'
          AND ($4='' OR strpos(lower(l.internal_no), lower($4)) > 0 OR l.id::text=lower($4))
          AND ($5::uuid IS NULL OR l.id > $5)
          AND EXISTS (
            SELECT FROM lot_business_warehouse w
            JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id)
            WHERE w.org_id=l.org_id AND w.lot_id=l.id AND g.member_id=$2
          )
        ORDER BY l.id LIMIT $6",
    )
    .bind(org)
    .bind(member)
    .bind(filter.sku_id)
    .bind(key)
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(super::page_response(&app, batches, limit, scope, |batch| {
        batch.id
    }))
}

pub(super) async fn verify_dates(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<lot::VerifyDates>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    Ok(Json(
        lot::verify_dates(&app.db, cmd, id, body.map_err(|_| Error::Invalid)?.0).await?,
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TraceFilter {
    warehouse_id: Option<Uuid>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum TraceKind {
    Lot,
    Serial,
    Recall,
}
pub(super) async fn trace(
    Extension(kind): Extension<TraceKind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    query: Result<axum::extract::Query<TraceFilter>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let filter = query.map_err(|_| Error::Invalid)?.0;
    read_trace(
        &app,
        &user,
        org,
        id,
        kind,
        filter.warehouse_id.map(|w| vec![w]),
        super::Page {
            limit: filter.limit,
            cursor: filter.cursor,
        },
    )
    .await
}

pub(super) async fn read_trace(
    app: &App,
    user: &User,
    org: Uuid,
    id: Uuid,
    kind: TraceKind,
    warehouses: Option<Vec<Uuid>>,
    page: super::Page,
) -> Result<Json<Value>, Error> {
    let (mode, operation) = match kind {
        TraceKind::Lot => ("lot", "lot.trace"),
        TraceKind::Serial => ("serial", "serial.trace"),
        TraceKind::Recall => ("lot", "lot.recall"),
    };
    let warehouse_filter = match warehouses.as_deref() {
        None => Value::Null,
        Some([single]) => serde_json::json!(single),
        Some(list) => serde_json::json!(list),
    };
    let binding = serde_json::json!([operation, id, warehouse_filter]).to_string();
    let (limit, after, scope) =
        super::page_start_at::<(Uuid, String)>(app, user, &binding, Some(org), page)?;
    let (mut tx, member) = super::catalog_reader(app, user, org, false).await?;
    let lot: Value = sqlx::query_scalar(LOT_SQL)
        .bind(org)
        .bind(member)
        .bind(id)
        .bind(&warehouses)
        .bind(mode)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    let (after_id, after_kind) = after.unzip();
    let rows = if matches!(kind, TraceKind::Recall) {
        // The lot and warehouse scope are verified above in the same read transaction.
        sqlx::query_as::<_, TraceRow>(
            "select c.id,'recall'::text as kind,
             jsonb_build_object('case_no',c.case_no,'status',c.status,'released_at',r.released_at,
                 'reason',left(c.reason,2000),'reason_truncated',char_length(c.reason)>2000) as detail
             from recall_lot r join recall_case c on (c.org_id,c.id)=(r.org_id,r.case_id)
             where r.org_id=$1 and r.lot_id=$2 and c.status in ('active','closed')
                 and ($3::uuid is null or ((c.status='active' and r.released_at is null),c.id)<($4,$3))
             order by (c.status='active' and r.released_at is null) desc,c.id desc limit $5",
        )
        .bind(org)
        .bind(id)
        .bind(after_id)
        .bind(after_kind.as_deref() == Some("active"))
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?
    } else {
        sqlx::query_as::<_, TraceRow>(ROWS_SQL)
            .bind(org)
            .bind(member)
            .bind(id)
            .bind(&warehouses)
            .bind(after_id)
            .bind(after_kind)
            .bind(limit + 1)
            .bind(true)
            .bind(true)
            .fetch_all(&mut *tx)
            .await?
    };
    tx.commit().await?;
    let mut page = super::page_response(app, rows, limit, scope, |r| {
        let order_key = if matches!(kind, TraceKind::Recall) {
            if r.detail["status"] == "active" && r.detail["released_at"].is_null() {
                "active".into()
            } else {
                "history".into()
            }
        } else {
            r.kind.clone()
        };
        (r.id, order_key)
    });
    page[mode] = lot;
    if matches!(kind, TraceKind::Recall) {
        page["trace_kind"] = json!("recall");
    }
    Ok(page)
}
