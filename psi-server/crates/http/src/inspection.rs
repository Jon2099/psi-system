use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::inspection::{self, Action, Create};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(inspection::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn transition(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<super::receipt::Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    Ok(Json(
        inspection::transition(
            &app.db,
            cmd,
            id,
            body.map_err(|_| Error::Invalid)?.expected_version,
            action,
        )
        .await?,
    ))
}

pub(super) async fn edit(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<inspection::Edit>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    Ok(Json(
        inspection::edit(&app.db, cmd, id, body.map_err(|_| Error::Invalid)?.0).await?,
    ))
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    status: Option<String>,
    warehouse_id: Option<Uuid>,
    lot_id: Option<Uuid>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(sqlx::FromRow, serde::Serialize)]
struct Row {
    id: Uuid,
    #[serde(flatten)]
    summary: Value,
}
const READ_ROLES: &[&str] = &[
    "quality_inspector",
    "quality_supervisor",
    "warehouse_operator",
    "warehouse_supervisor",
];
impl Filter {
    async fn fetch(
        &self,
        db: &mut sqlx::PgConnection,
        org: Uuid,
        member: Uuid,
        after: Option<Uuid>,
        id: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Row>, Error> {
        Ok(sqlx::query_as(include_str!("../sql/inspections.sql"))
            .bind(org)
            .bind(member)
            .bind(&self.status)
            .bind(self.warehouse_id)
            .bind(self.lot_id)
            .bind(after)
            .bind(id)
            .bind(limit)
            .fetch_all(db)
            .await?)
    }
}
pub(super) async fn list(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<axum::extract::Query<Filter>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let mut filter = query.map_err(|_| Error::Invalid)?.0;
    if filter
        .status
        .as_deref()
        .is_some_and(|s| !matches!(s, "draft" | "posted" | "reversed"))
    {
        return Err(Error::Invalid);
    }
    let binding = serde_json::json!([
        "inspections",
        filter.status,
        filter.warehouse_id,
        filter.lot_id
    ])
    .to_string();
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
    let (mut tx, member) = super::purchase::reader(&app, &user, org, READ_ROLES).await?;
    let rows = filter
        .fetch(&mut tx, org, member, after, None, limit + 1)
        .await?;
    tx.commit().await?;
    Ok(super::page_response(&app, rows, limit, scope, |r| r.id))
}
pub(super) async fn detail(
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
    let (mut tx, member) = super::purchase::reader(&app, &user, org, READ_ROLES).await?;
    let row = Filter::default()
        .fetch(&mut tx, org, member, None, Some(id), 1)
        .await?
        .pop()
        .ok_or(Error::Hidden)?;
    tx.commit().await?;
    let mut result = row.summary;
    result["id"] = id.to_string().into();
    Ok(Json(result))
}
