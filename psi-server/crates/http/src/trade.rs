use super::{App, Error, RequestIds, purchase::command};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
};
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Value>, Error> {
    let org = super::selected_org(&headers, &user)?;
    let posting = Uuid::parse_str(&raw).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = super::purchase::reader(
        &app,
        &user,
        org,
        &["warehouse_operator", "warehouse_supervisor"],
    )
    .await?;
    let view = sqlx::query_scalar(include_str!("../sql/trade_posting.sql"))
        .bind(org)
        .bind(member)
        .bind(posting)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    Ok(Json(view))
}
pub(super) async fn retry(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Result<Json<psi_application::trade::Retry>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    let posting = raw.parse().map_err(|_| Error::Invalid)?;
    Ok(Json(
        psi_application::trade::retry(&app.db, cmd, posting, body.map_err(|_| Error::Invalid)?.0)
            .await?,
    ))
}
