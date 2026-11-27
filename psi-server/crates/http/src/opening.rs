use super::{App, Error, Page, RequestIds, purchase::command, selected_org};
use axum::{
    Extension, Json,
    extract::{
        Path, Query, RawQuery, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
};
use psi_application::opening::{self, Action, read::View};
use psi_grpc::User;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<opening::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        Json(
            opening::create(
                &app.db,
                command(&headers, &user, &ids)?,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}
pub(super) async fn transition(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<super::receipt::Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        opening::transition(
            &app.db,
            command(&headers, &user, &ids)?,
            id.parse().map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.expected_version,
            action,
        )
        .await?,
    ))
}
async fn view(
    app: &App,
    user: &User,
    org: Uuid,
    id: Uuid,
) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, View), Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let v = View::load(&mut tx, org, id, &user.iss, user.sub).await?;
    Ok((tx, v))
}
pub(super) async fn detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, Error> {
    if raw.is_some_and(|s| !s.is_empty()) {
        return Err(Error::Invalid);
    }
    let (tx, v) = view(
        &app,
        &user,
        selected_org(&headers, &user)?,
        id.parse().map_err(|_| Error::Invalid)?,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(v.detail))
}
pub(super) async fn rows(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let id = id.parse().map_err(|_| Error::Invalid)?;
    let (limit, after, scope) = super::page_start(
        &app,
        &user,
        &format!("opening.rows:{id}"),
        Some(org),
        query.map_err(|_| Error::Invalid)?.0,
    )?;
    let (mut tx, v) = view(&app, &user, org, id).await?;
    let mut rows = v.rows(&mut tx, after, limit + 1).await?;
    tx.commit().await?;
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last()
            .map(|(id, _)| super::cursor::encode(&app.cursor_key, scope, *id))
    } else {
        None
    };
    Ok(Json(
        json!({"items":rows.into_iter().map(|(_,v)|v).collect::<Vec<_>>(),"next_cursor":next,"read_at":chrono::Utc::now()}),
    ))
}
