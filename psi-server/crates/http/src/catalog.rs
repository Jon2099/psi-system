use super::{App, Error, Page, catalog_reader, page_response, page_start, selected_org};
use axum::{
    Extension, Json,
    extract::{Path, Query, RawQuery, State, rejection::QueryRejection},
    http::HeaderMap,
};
use psi_grpc::User;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resource {
    Skus,
    Partners,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filters {
    q: Option<String>,
    enabled: Option<bool>,
    kind: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(sqlx::FromRow, Serialize)]
struct Entry {
    id: Uuid,
    code: String,
    name: String,
    enabled: bool,
}

pub(super) async fn list(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    qs: Result<Query<Filters>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let filters = qs.map_err(|_| Error::Invalid)?.0;
    let kind = filters.kind.as_deref();
    let q = filters.q.as_deref().unwrap_or("").trim();
    let name = match resource {
        Resource::Skus => "skus",
        Resource::Partners => "partners",
    };
    if kind.is_some_and(|k| {
        resource == Resource::Skus || !matches!(k, "supplier" | "customer" | "producer")
    }) {
        return Err(Error::Invalid);
    }
    let binding = serde_json::json!([name, q, filters.enabled, kind]).to_string();
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &binding,
        Some(org),
        Page {
            limit: filters.limit,
            cursor: filters.cursor,
        },
    )?;
    let (mut tx, _) = catalog_reader(&app, &user, org, true).await?;
    let sql=match resource {
        Resource::Skus=>"SELECT id,code,name,enabled FROM sku WHERE org_id=$1 AND ($2::uuid IS NULL OR id>$2)
            AND ($3::bool IS NULL OR enabled=$3) AND (strpos(lower(code),lower($4))>0 OR strpos(lower(name),lower($4))>0)
            ORDER BY id LIMIT $5",
        Resource::Partners=>"SELECT id,code,name,enabled FROM partner WHERE org_id=$1 AND ($2::uuid IS NULL OR id>$2)
            AND ($3::bool IS NULL OR enabled=$3) AND (strpos(lower(code),lower($4))>0 OR strpos(lower(name),lower($4))>0)
            AND ($6::text IS NULL OR CASE $6 WHEN 'supplier' THEN is_supplier WHEN 'customer' THEN is_customer WHEN 'producer' THEN is_producer END)
            ORDER BY id LIMIT $5"
    };
    let mut query = sqlx::query_as::<_, Entry>(sql)
        .bind(org)
        .bind(after)
        .bind(filters.enabled)
        .bind(q)
        .bind(limit + 1);
    if resource == Resource::Partners {
        query = query.bind(kind);
    }
    let rows = query.fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(page_response(&app, rows, limit, scope, |r| r.id))
}

pub(super) async fn detail(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, Error> {
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(Error::Invalid);
    }
    let org = selected_org(&headers, &user)?;
    let id = Uuid::parse_str(&id).map_err(|_| Error::Invalid)?;
    let (mut tx, _) = catalog_reader(&app, &user, org, true).await?;
    let sql=match resource {
        Resource::Skus=>include_str!("../sql/sku_detail.sql"),
        Resource::Partners=>"SELECT jsonb_build_object('id',id,'code',code,'name',name,'enabled',enabled,
            'is_supplier',is_supplier,'is_customer',is_customer,'is_producer',is_producer,'min_delivery_days',min_delivery_days)
            FROM partner WHERE org_id=$1 AND id=$2",
    };
    let result = sqlx::query_scalar(sql)
        .bind(org)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    tx.commit().await?;
    Ok(Json(result))
}

pub(super) async fn create(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<super::RequestIds>,
    headers: HeaderMap,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Result<(axum::http::StatusCode, Json<Value>), Error> {
    use psi_application::catalog::{self, New};
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    let raw = body.map_err(|_| Error::Invalid)?.0;
    let input = match resource {
        Resource::Skus => New::Sku(serde_json::from_value(raw).map_err(|_| Error::Invalid)?),
        Resource::Partners => {
            New::Partner(serde_json::from_value(raw).map_err(|_| Error::Invalid)?)
        }
    };
    Ok((
        axum::http::StatusCode::CREATED,
        Json(catalog::create(&app.db, cmd, input).await?),
    ))
}
pub(super) async fn tracking(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<super::RequestIds>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<psi_application::catalog::Tracking>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    Ok(Json(
        psi_application::catalog::tracking(
            &app.db,
            cmd,
            id.parse().map_err(|_| Error::Invalid)?,
            body.map_err(|_| Error::Invalid)?.0,
        )
        .await?,
    ))
}
