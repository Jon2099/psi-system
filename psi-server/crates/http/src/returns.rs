use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::returns::{self, custody};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    Extension(kind): Extension<returns::Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<returns::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    let reply = returns::create(&app.db, cmd, kind, body.map_err(|_| Error::Invalid)?.0).await?;
    Ok((StatusCode::CREATED, Json(reply)))
}

pub(super) async fn post(
    Extension(kind): Extension<returns::Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<super::receipt::Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    let reply = returns::post(
        &app.db,
        cmd,
        kind,
        id,
        body.map_err(|_| Error::Invalid)?.expected_version,
    )
    .await?;
    Ok(Json(reply))
}

pub(super) async fn register(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<custody::Register>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    let reply = custody::register(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?;
    Ok((StatusCode::CREATED, Json(reply)))
}

pub(super) async fn claim(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<custody::Claim>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    let reply = custody::claim(&app.db, cmd, id, body.map_err(|_| Error::Invalid)?.0).await?;
    Ok(Json(reply))
}

pub(super) async fn custody_detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let org = super::selected_org(&headers, &user)?;
    let (mut tx, member) = super::purchase::reader(
        &app,
        &user,
        org,
        &["warehouse_operator", "warehouse_supervisor"],
    )
    .await?;
    let row = sqlx::query_scalar(include_str!("../sql/custody_detail.sql"))
        .bind(org)
        .bind(member)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    tx.commit().await?;
    Ok(Json(row))
}
