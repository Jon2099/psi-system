use super::{App, Error, Page, catalog_reader, page_response, page_start, selected_org};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, RawQuery, State, rejection::QueryRejection},
    http::HeaderMap,
    routing::{get, put},
};
use psi_application::catalog::{self, Edit, Entity, New, Revision, UnitChange};
use psi_grpc::User;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resource {
    Skus,
    Partners,
    Warehouses,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Business,
    Maintenance,
}

impl Resource {
    fn entity(self) -> Entity {
        match self {
            Self::Skus => Entity::Sku,
            Self::Partners => Entity::Partner,
            Self::Warehouses => Entity::Warehouse,
        }
    }
}

pub(super) fn management(resource: Resource) -> Router<App> {
    let router = Router::new()
        .route("/", get(list).post(create))
        .route("/{id}", get(detail).put(edit))
        .route("/{id}/status", put(status));
    let router = if resource == Resource::Skus {
        router.route("/{id}/units", put(unit))
    } else {
        router
    };
    router
        .layer(Extension(resource))
        .layer(Extension(Mode::Maintenance))
}

async fn reader<'a>(
    app: &'a App,
    user: &User,
    org: Uuid,
    mode: Mode,
) -> Result<sqlx::Transaction<'a, sqlx::Postgres>, Error> {
    let (mut tx, member) = catalog_reader(app, user, org, true).await?;
    if mode == Mode::Maintenance {
        let can_maintain: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM member_capability WHERE org_id=$1 AND member_id=$2 AND capability='catalog.manage')",
        ).bind(org).bind(member).fetch_one(&mut *tx).await?;
        if !can_maintain {
            return Err(Error::Denied);
        }
    }
    Ok(tx)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
}

pub(super) async fn list(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(mode): Extension<Mode>,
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
        Resource::Warehouses => "catalog-warehouses",
    };
    if kind.is_some_and(|k| {
        resource != Resource::Partners || !matches!(k, "supplier" | "customer" | "producer")
    }) {
        return Err(Error::Invalid);
    }
    let mut binding = serde_json::json!([name, q, filters.enabled, kind]);
    if mode == Mode::Maintenance {
        binding
            .as_array_mut()
            .expect("cursor binding")
            .push(serde_json::json!("maintenance"));
    }
    let binding = binding.to_string();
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
    let mut tx = reader(&app, &user, org, mode).await?;
    let sql=match resource {
        Resource::Skus=>"SELECT id,code,name,enabled,NULL::text AS kind FROM sku WHERE org_id=$1 AND ($2::uuid IS NULL OR id>$2)
            AND ($3::bool IS NULL OR enabled=$3) AND (strpos(lower(code),lower($4))>0 OR strpos(lower(name),lower($4))>0)
            ORDER BY id LIMIT $5",
        Resource::Partners=>"SELECT id,code,name,enabled,NULL::text AS kind FROM partner WHERE org_id=$1 AND ($2::uuid IS NULL OR id>$2)
            AND ($3::bool IS NULL OR enabled=$3) AND (strpos(lower(code),lower($4))>0 OR strpos(lower(name),lower($4))>0)
            AND ($6::text IS NULL OR CASE $6 WHEN 'supplier' THEN is_supplier WHEN 'customer' THEN is_customer WHEN 'producer' THEN is_producer END)
            ORDER BY id LIMIT $5",
        Resource::Warehouses=>"SELECT id,code,name,enabled,kind FROM warehouse WHERE org_id=$1 AND NOT system_managed
            AND ($2::uuid IS NULL OR id>$2) AND ($3::bool IS NULL OR enabled=$3)
            AND (strpos(lower(code),lower($4))>0 OR strpos(lower(name),lower($4))>0)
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
    Extension(mode): Extension<Mode>,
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
    let mut tx = reader(&app, &user, org, mode).await?;
    let sql=match (resource,mode) {
        (Resource::Skus,_)=>include_str!("../sql/sku_detail.sql"),
        (Resource::Partners,Mode::Business)=>"SELECT jsonb_build_object('id',id,'code',code,'name',name,'enabled',enabled,
            'is_supplier',is_supplier,'is_customer',is_customer,'is_producer',is_producer,'min_delivery_days',min_delivery_days)
            FROM partner WHERE org_id=$1 AND id=$2",
        (Resource::Partners,Mode::Maintenance)=>"SELECT jsonb_build_object('id',id,'code',code,'name',name,'enabled',enabled,
            'is_supplier',is_supplier,'is_customer',is_customer,'is_producer',is_producer,'min_delivery_days',min_delivery_days,
            'contact_ref',contact_ref,'catalog_version',catalog_version) FROM partner WHERE org_id=$1 AND id=$2",
        (Resource::Warehouses,_)=>"SELECT jsonb_build_object('id',id,'code',code,'name',name,'enabled',enabled,'kind',kind,'timezone',timezone,
            'catalog_version',catalog_version) FROM warehouse WHERE org_id=$1 AND id=$2 AND NOT system_managed",
    };
    let mut result: Value = sqlx::query_scalar(sql)
        .bind(org)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    if resource == Resource::Skus && mode == Mode::Business {
        result
            .as_object_mut()
            .expect("SKU detail is an object")
            .remove("catalog_version");
    }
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
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    let raw = body.map_err(|_| Error::Invalid)?.0;
    let input = match resource {
        Resource::Skus => New::Sku(serde_json::from_value(raw).map_err(|_| Error::Invalid)?),
        Resource::Partners => {
            New::Partner(serde_json::from_value(raw).map_err(|_| Error::Invalid)?)
        }
        Resource::Warehouses => {
            New::Warehouse(serde_json::from_value(raw).map_err(|_| Error::Invalid)?)
        }
    };
    Ok((
        axum::http::StatusCode::CREATED,
        Json(catalog::create(&app.db, cmd, input).await?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeRequest<T> {
    revision: Revision,
    data: T,
}

async fn edit(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<super::RequestIds>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<ChangeRequest<Value>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    let ChangeRequest { revision, data } = body.map_err(|_| Error::Invalid)?.0;
    let input = match resource {
        Resource::Skus => Edit::Sku(serde_json::from_value(data).map_err(|_| Error::Invalid)?),
        Resource::Partners => {
            Edit::Partner(serde_json::from_value(data).map_err(|_| Error::Invalid)?)
        }
        Resource::Warehouses => {
            Edit::Warehouse(serde_json::from_value(data).map_err(|_| Error::Invalid)?)
        }
    };
    Ok(Json(
        catalog::edit(&app.db, cmd, id, revision, input).await?,
    ))
}

async fn status(
    State(app): State<App>,
    Extension(resource): Extension<Resource>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<super::RequestIds>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<ChangeRequest<bool>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    let ChangeRequest { revision, data } = body.map_err(|_| Error::Invalid)?.0;
    Ok(Json(
        catalog::set_enabled(&app.db, cmd, id, resource.entity(), revision, data).await?,
    ))
}

async fn unit(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<super::RequestIds>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    body: Result<Json<ChangeRequest<UnitChange>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, Error> {
    let cmd = super::purchase::command(&headers, &user, &ids)?;
    let ChangeRequest { revision, data } = body.map_err(|_| Error::Invalid)?.0;
    Ok(Json(catalog::unit(&app.db, cmd, id, revision, data).await?))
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
