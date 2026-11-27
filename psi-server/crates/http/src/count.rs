use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::count::{self, Action};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<count::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(count::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn record(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<count::Observations>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    Ok(Json(
        count::record(&app.db, cmd, doc, body.map_err(|_| Error::Invalid)?.0).await?,
    ))
}
pub(super) async fn discover(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<count::Discovery>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(count::discover(&app.db, cmd, doc, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn transition(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<count::Change>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    Ok(Json(
        count::transition(
            &app.db,
            cmd,
            doc,
            action,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
