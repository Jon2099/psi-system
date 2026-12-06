use super::{
    App, Error, Page, RequestIds, access::catalog_reader, access::command, page_response,
    page_start, selected_org,
};
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
};
use psi_application::recall;
use psi_grpc::User;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<recall::Create>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(recall::create(&app.db, cmd, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn activate(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<super::receipt::Version>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok(Json(
        recall::activate(
            &app.db,
            cmd,
            Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.expected_version,
        )
        .await?,
    ))
}

pub(super) async fn dispose(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<recall::Disposition>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(
            recall::dispose(
                &app.db,
                cmd,
                Uuid::parse_str(&id).map_err(|_| Error::Invalid)?,
                body.map_err(|_| Error::Invalid)?.0,
            )
            .await?,
        ),
    ))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    status: Option<String>,
    warehouse_id: Option<Uuid>,
    lot_id: Option<Uuid>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(Serialize, sqlx::FromRow)]
struct Row {
    id: Uuid,
    #[serde(flatten)]
    detail: Value,
}
impl Filter {
    async fn read(
        &self,
        db: &mut sqlx::PgConnection,
        org: Uuid,
        member: Uuid,
        after: Option<Uuid>,
        id: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Row>, Error> {
        Ok(sqlx::query_as(include_str!("../sql/recalls.sql"))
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
    query: Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let mut f = query.map_err(|_| Error::Invalid)?.0;
    if f.status
        .as_deref()
        .is_some_and(|s| !matches!(s, "draft" | "active" | "closed"))
    {
        return Err(Error::Invalid);
    }
    let binding = json!(["recall", f.status, f.warehouse_id, f.lot_id]).to_string();
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &binding,
        Some(org),
        Page {
            limit: f.limit,
            cursor: f.cursor.take(),
        },
    )?;
    let (mut tx, member) = catalog_reader(&app, &user, org, false).await?;
    let rows = f.read(&mut tx, org, member, after, None, limit + 1).await?;
    tx.commit().await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}
async fn shipment_page(
    app: &App,
    user: &User,
    tx: &mut sqlx::PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    page: Page,
) -> Result<Value, Error> {
    let (limit, after, scope) = page_start(
        app,
        user,
        &json!(["recall.shipments", id]).to_string(),
        Some(org),
        page,
    )?;
    let rows = sqlx::query_as::<_, Row>(include_str!("../sql/recall_shipments.sql"))
        .bind(org)
        .bind(member)
        .bind(id)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(tx)
        .await?;
    Ok(page_response(app, rows, limit, scope, |r| r.id).0)
}
pub(super) async fn shipments(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    page: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = catalog_reader(&app, &user, org, false).await?;
    if Filter::default()
        .read(&mut tx, org, member, None, Some(id), 1)
        .await?
        .is_empty()
    {
        return Err(Error::Hidden);
    }
    let page = shipment_page(
        &app,
        &user,
        &mut tx,
        org,
        member,
        id,
        page.map_err(|_| Error::Invalid)?.0,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(page))
}
pub(super) async fn detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, member) = catalog_reader(&app, &user, org, false).await?;
    let row = Filter::default()
        .read(&mut tx, org, member, None, Some(id), 1)
        .await?
        .pop()
        .ok_or(Error::Hidden)?;
    let mut result = json!(row);
    result["shipments"] = shipment_page(
        &app,
        &user,
        &mut tx,
        org,
        member,
        id,
        Page {
            limit: None,
            cursor: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(result))
}

pub(super) async fn notify(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path((id, line)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Json<recall::Notice>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok(Json(
        recall::notify(&app.db, cmd, id, line, body.map_err(|_| Error::Invalid)?.0).await?,
    ))
}
pub(super) async fn request_review(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<recall::RequestReview>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok((
        StatusCode::CREATED,
        Json(recall::request_review(&app.db, cmd, id, body.map_err(|_| Error::Invalid)?.0).await?),
    ))
}
pub(super) async fn decide(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path((id, review)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Result<Json<recall::Decision>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = command(&headers, &user, &ids)?;
    Ok(Json(
        recall::decide(
            &app.db,
            cmd,
            id,
            review,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
const QUALITY: &[&str] = &["quality_inspector", "quality_supervisor"];
pub(super) async fn reviews(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    page: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &json!(["recall.reviews", id]).to_string(),
        Some(org),
        page.map_err(|_| Error::Invalid)?.0,
    )?;
    let (mut tx, member) = super::access::reader(&app, &user, org, QUALITY).await?;
    if Filter::default()
        .read(&mut tx, org, member, None, Some(id), 1)
        .await?
        .is_empty()
    {
        return Err(Error::Hidden);
    }
    let rows: Vec<Row> = sqlx::query_as(include_str!("../sql/recall_reviews.sql"))
        .bind(org)
        .bind(member)
        .bind(id)
        .bind(None::<Uuid>)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}
pub(super) async fn review(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path((id, review)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let (mut tx, member) = super::access::reader(&app, &user, org, QUALITY).await?;
    let row: Row = sqlx::query_as(include_str!("../sql/recall_reviews.sql"))
        .bind(org)
        .bind(member)
        .bind(id)
        .bind(review)
        .bind(None::<Uuid>)
        .bind(1_i64)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    tx.commit().await?;
    Ok(Json(json!(row)))
}
