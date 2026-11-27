use super::{App, Error, Page, RequestIds, page_response, page_start, purchase, selected_org};
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::HeaderMap,
};
use psi_application::alert::{self, Action};
use psi_grpc::User;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(super) enum Feed {
    Alerts,
    Inbox,
}

#[derive(sqlx::FromRow, Serialize)]
struct Row {
    id: Uuid,
    #[serde(flatten)]
    detail: Value,
}

pub(super) async fn list(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(feed): Extension<Feed>,
    headers: HeaderMap,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let inbox = matches!(feed, Feed::Inbox);
    let (limit, after, scope) = page_start(
        &app,
        &user,
        if inbox { "notifications" } else { "alerts" },
        Some(org),
        query.map_err(|_| Error::Invalid)?.0,
    )?;
    let (mut tx, member) = purchase::reader(&app, &user, org, alert::ROLES).await?;
    let rows = sqlx::query_as::<_, Row>(include_str!("../sql/alerts.sql"))
        .bind(org)
        .bind(member)
        .bind(after)
        .bind(inbox)
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}

pub(super) async fn change(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(action): Extension<Action>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: Result<Json<alert::Change>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = purchase::command(&headers, &user, &ids)?;
    Ok(Json(
        alert::change(
            &app.db,
            cmd,
            raw.parse().map_err(|_| Error::Invalid)?,
            action,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
