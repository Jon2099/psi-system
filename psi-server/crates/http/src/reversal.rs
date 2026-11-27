use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::reversal::{self, Action};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<reversal::Draft>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(reversal::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&raw).map_err(|_| Error::Invalid)?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(Json(
        reversal::read(&mut tx, org, &user.iss, user.sub, id).await?,
    ))
}
pub(super) async fn transition(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<reversal::Decision>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    let (status, reply) = reversal::act(
        &app.db,
        cmd,
        doc,
        action,
        body.map_err(|_| Error::Invalid)?.0,
    )
    .await?;
    Ok((
        if status == 202 {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        Json(reply),
    ))
}
