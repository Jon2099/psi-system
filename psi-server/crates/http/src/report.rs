use super::{
    App, Error, Page, RequestIds,
    purchase::{command, reader},
    selected_org,
};
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
};
use psi_application::report;
use psi_grpc::User;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<report::InventoryPeriod>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        Json(
            report::create(
                &app.db,
                command(&headers, &user, &ids)?,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}
pub(super) async fn sales(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<report::SalesPeriod>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        Json(
            report::sales(
                &app.db,
                command(&headers, &user, &ids)?,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}
pub(super) async fn detail(
    Extension(kind): Extension<report::Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&raw).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = reader(&app, &user, org, kind.roles()).await?;
    let reply = report::summary(kind, &mut tx, org, member, id).await?;
    tx.commit().await?;
    Ok(Json(reply))
}
pub(super) async fn evidence(
    Extension(kind): Extension<report::Kind>,
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&raw).map_err(|_| Error::Invalid)?;
    read_evidence(
        &app,
        &user,
        org,
        kind,
        id,
        query.map_err(|_| Error::Invalid)?.0,
        report::EvidenceRows::All,
    )
    .await
}
pub(super) async fn read_evidence(
    app: &App,
    user: &User,
    org: Uuid,
    kind: report::Kind,
    id: Uuid,
    page: Page,
    rows: report::EvidenceRows,
) -> Result<Json<Value>, Error> {
    let (mut tx, member) = reader(app, user, org, kind.roles()).await?;
    let prefix = match kind {
        report::Kind::Inventory => "inventory-evidence",
        report::Kind::Sales => "sales-evidence",
    };
    let binding = match rows {
        report::EvidenceRows::All => format!("{prefix}/{id}"),
        report::EvidenceRows::NetLoss => format!("{prefix}/{id}/net-loss"),
    };
    let (limit, after, scope) = super::page_start_at::<i32>(app, user, &binding, Some(org), page)?;
    let (rows, metadata) = report::evidence_page(
        kind,
        &mut tx,
        org,
        member,
        id,
        after.unwrap_or(0),
        limit + 1,
        rows,
    )
    .await?;
    tx.commit().await?;
    let mut page = super::page_response(app, rows, limit, scope, |r| r.row_no);
    page.as_object_mut()
        .ok_or(Error::State)?
        .extend(metadata.as_object().ok_or(Error::State)?.clone());
    Ok(page)
}
