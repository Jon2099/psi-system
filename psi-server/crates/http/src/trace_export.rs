use super::{App, Error, RequestIds, purchase::command, selected_org};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use object_store::GetOptions;
use psi_application::trace_export::{self, Export, storage};
use psi_grpc::User;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(lot): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<trace_export::Request>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    app.trace_storage.as_ref().ok_or(Error::Unavailable)?;
    let cmd = command(&headers, &user, &ids)?;
    let reply =
        trace_export::request(&app.db, cmd, lot, body.map_err(|_| Error::Invalid)?.0).await?;
    Ok((StatusCode::ACCEPTED, Json(reply)))
}

pub(super) async fn status(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    let (tx, export) = authorize(&app, &user, &headers, id).await?;
    tx.commit().await?;
    Ok(Json(json!({
        "id":id,
        "lot_id":export.scope.lot_id,
        "warehouse_ids":export.scope.warehouse_ids,
        "include_cost":export.scope.include_cost,
        "include_contacts":export.scope.include_contacts,
        "status":if export.expired {"expired"} else {&export.status},
        "requested_at":export.requested_at,
        "snapshot_at":export.snapshot_at,
        "generated_at":export.generated_at,
        "expires_at":export.expires_at,
        "row_count":export.row_count,
        "byte_count":export.byte_count,
        "sha256_base64":export.sha256.map(|digest| STANDARD.encode(digest)),
        "error_code":export.error_code,
    })))
}

async fn authorize<'a>(
    app: &'a App,
    user: &User,
    headers: &HeaderMap,
    id: Uuid,
) -> Result<(Transaction<'a, Postgres>, Export), Error> {
    let org = selected_org(headers, user)?;
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let member: Uuid = sqlx::query_scalar(
        "SELECT id FROM member WHERE org_id=$1 AND issuer=$2 AND subject=$3 AND enabled",
    )
    .bind(org)
    .bind(&user.iss)
    .bind(user.sub.to_string())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Denied)?;
    let export = Export::read(&mut tx, org, member, id).await?;
    Ok((tx, export))
}

pub(super) async fn download(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let (tx, export) = authorize(&app, &user, &headers, id).await?;
    tx.commit().await?;
    if export.expired {
        return Err(Error::TraceExportExpired);
    }
    if export.status != "ready" {
        return Err(Error::State);
    }
    let store = app.trace_storage.as_ref().ok_or(Error::Unavailable)?;
    let path = storage::key(
        export.scope.org_id,
        id,
        export.lease_id.ok_or(Error::Unavailable)?,
    );
    let tag = export.object_etag.ok_or(Error::Unavailable)?;
    let size = export.byte_count.ok_or(Error::Unavailable)?;
    let digest = export.sha256.ok_or(Error::Unavailable)?;
    let object = store
        .get_opts(
            &path,
            GetOptions {
                if_match: Some(tag.clone()),
                ..Default::default()
            },
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    if Some(tag) != object.meta.e_tag || u64::try_from(size).ok() != Some(object.meta.size) {
        return Err(Error::Unavailable);
    }
    let (mut tx, current) = authorize(&app, &user, &headers, id).await?;
    if current.expired {
        return Err(Error::TraceExportExpired);
    }
    if !app.clock.healthy() {
        return Err(Error::ClockUntrusted);
    }
    sqlx::query(
        "INSERT INTO audit_event(org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,
             resource_id,after_summary,request_id,correlation_id,occurred_at)
         VALUES($1,$2,$3,$4,$5,'trace_export.download','trace_export',$6,$7,$8,$9,clock_timestamp())",
    )
    .bind(export.scope.org_id)
    .bind(Uuid::now_v7())
    .bind(export.scope.member_id.to_string())
    .bind(&user.iss)
    .bind(user.sub.to_string())
    .bind(id)
    .bind(json!({"warehouse_ids":export.scope.warehouse_ids,
        "include_cost":export.scope.include_cost,"include_contacts":export.scope.include_contacts}))
    .bind(&ids.id)
    .bind(&ids.correlation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"trace-{id}.ndjson\""),
        )
        .header(header::CONTENT_LENGTH, size)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(
            "content-digest",
            format!("sha-256=:{}:", STANDARD.encode(digest)),
        )
        .body(Body::from_stream(object.into_stream()))
        .map_err(|_| Error::Unavailable)
}
