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
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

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
    let mode = match kind {
        TraceKind::Lot => "lot",
        TraceKind::Serial => "serial",
    };
    let warehouse_filter = match warehouses.as_deref() {
        None => Value::Null,
        Some([single]) => serde_json::json!(single),
        Some(list) => serde_json::json!(list),
    };
    let binding = serde_json::json!([format!("{mode}.trace"), id, warehouse_filter]).to_string();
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
    let rows = sqlx::query_as::<_, TraceRow>(ROWS_SQL)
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
        .await?;
    tx.commit().await?;
    let mut page = super::page_response(app, rows, limit, scope, |r| (r.id, r.kind.clone()));
    page[mode] = lot;
    Ok(page)
}
