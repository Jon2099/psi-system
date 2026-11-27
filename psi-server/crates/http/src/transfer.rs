use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use psi_application::transfer::{self, Action};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<transfer::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(transfer::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn settle(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<transfer::Settlement>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(
            transfer::settle(
                &app.db,
                cmd,
                doc,
                action,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}

pub(super) async fn change(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<transfer::DraftAction>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<transfer::Decision>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let doc = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let reply = transfer::change(
        &app.db,
        command(&headers, &user, &ids)?,
        doc,
        action,
        body.map_err(|_| Error::Invalid)?.0,
    )
    .await?;
    Ok(Json(reply))
}
