use super::{App, Error, RequestIds, purchase::command, receipt::Version};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::sales;
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<sales::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        Json(
            sales::create(
                &app.db,
                command(&headers, &user, &ids)?,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}
pub(super) async fn confirm(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        sales::confirm(
            &app.db,
            command(&headers, &user, &ids)?,
            Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.expected_version,
        )
        .await?,
    ))
}
pub(super) async fn reserve(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<sales::Reserve>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        sales::reserve(
            &app.db,
            command(&headers, &user, &ids)?,
            Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}

pub(super) async fn release(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<sales::Release>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        sales::release(
            &app.db,
            command(&headers, &user, &ids)?,
            Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}

pub(super) async fn reallocate(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<sales::Reallocate>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    Ok(Json(
        sales::reallocate(
            &app.db,
            command(&headers, &user, &ids)?,
            Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
