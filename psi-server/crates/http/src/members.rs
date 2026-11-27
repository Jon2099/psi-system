use super::{App, Error, Page, RequestIds, cursor, page_start, purchase::command, selected_org};
use axum::{
    Extension, Json,
    extract::{
        Path, Query, RawQuery, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use psi_application::members::{self as model, Change, Member};
use psi_grpc::User;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

type Body<T> = Result<Json<T>, JsonRejection>;
async fn reader(
    app: &App,
    user: &User,
    org: Uuid,
    admin: bool,
) -> Result<(Transaction<'static, Postgres>, Member), Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let actor = model::actor(&mut tx, org, &user.iss, user.sub, admin).await?;
    Ok((tx, actor))
}
fn no_query(raw: Option<String>) -> Result<(), Error> {
    if raw.is_some_and(|s| !s.is_empty()) {
        return Err(Error::Invalid);
    }
    Ok(())
}
pub(super) async fn access(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Json<Value>, Error> {
    no_query(q)?;
    let org = selected_org(&headers, &user)?;
    let (tx, actor) = reader(&app, &user, org, false).await?;
    tx.commit().await?;
    Ok(Json(actor.access(org)))
}
pub(super) async fn detail(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Result<Json<Value>, Error> {
    no_query(q)?;
    let org = selected_org(&headers, &user)?;
    let id = id.parse().map_err(|_| Error::Invalid)?;
    let (mut tx, actor) = reader(&app, &user, org, true).await?;
    let target = model::get(&mut tx, org, id).await?;
    let result = target.detail(&actor, &target, model::active_admins(&mut tx, org).await?);
    tx.commit().await?;
    Ok(Json(result))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    enabled: Option<bool>,
    role: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}
pub(super) async fn list(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let f = query.map_err(|_| Error::Invalid)?.0;
    if f.role
        .as_deref()
        .is_some_and(|r| !model::ROLES.iter().any(|(code, _)| *code == r))
    {
        return Err(Error::Invalid);
    }
    let binding = json!(["members", f.enabled, f.role]).to_string();
    let (limit, after, scope) = page_start(
        &app,
        &user,
        &binding,
        Some(org),
        Page {
            limit: f.limit,
            cursor: f.cursor,
        },
    )?;
    let (mut tx, actor) = reader(&app, &user, org, true).await?;
    let mut rows = model::list(
        &mut tx,
        org,
        None,
        f.enabled,
        f.role.as_deref(),
        after,
        limit + 1,
    )
    .await?;
    let admins = model::active_admins(&mut tx, org).await?;
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last()
            .map(|r| cursor::encode(&app.cursor_key, scope, r.member_id))
    } else {
        None
    };
    let items: Vec<_> = rows.iter().map(|r| r.detail(&actor, r, admins)).collect();
    tx.commit().await?;
    Ok(Json(
        json!({"items":items,"next_cursor":next,"read_at":Utc::now()}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    member_id: Option<Uuid>,
    q: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}
#[derive(sqlx::FromRow, serde::Serialize)]
struct WarehouseOption {
    id: Uuid,
    code: String,
    name: String,
    enabled: bool,
    can_add: bool,
    can_remove: bool,
}
pub(super) async fn options(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    headers: HeaderMap,
    query: Result<Query<Options>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let org = selected_org(&headers, &user)?;
    let f = query.map_err(|_| Error::Invalid)?.0;
    let (mut tx, actor) = reader(&app, &user, org, true).await?;
    let target = match f.member_id {
        Some(id) => Some(model::get(&mut tx, org, id).await?),
        None => None,
    };
    let search = f.q.as_deref().unwrap_or("").trim();
    let binding = json!(["member.grant-options", f.member_id, search]).to_string();
    let (limit, _, mut scope) = page_start(
        &app,
        &user,
        &binding,
        Some(org),
        Page {
            limit: f.limit,
            cursor: None,
        },
    )?;
    let target_version = target.as_ref().map(|m| m.version);
    let admins = model::active_admins(&mut tx, org).await?;
    scope.grants = Some(cursor::GrantScope {
        target_version,
        authorization: Sha256::digest(
            serde_json::to_vec(&(
                &actor.roles,
                &actor.warehouse_ids,
                &actor.disabled_warehouses,
                &actor.direct_capabilities,
                actor.cost_access,
                admins == 1,
            ))
            .expect("grant scope"),
        )
        .into(),
    });
    let after = f
        .cursor
        .as_ref()
        .map(|c| cursor::decode::<Uuid>(&app.cursor_key, c, &scope))
        .transpose()?;
    let own = f.member_id == Some(actor.member_id);
    let complete = target.as_ref().is_none_or(|m| actor.covers(m));
    let mut rows:Vec<WarehouseOption>=sqlx::query_as("SELECT w.id,w.code,w.name,w.enabled,
        (w.enabled AND old.member_id IS NULL AND NOT $7 AND $8) AS can_add,(old.member_id IS NOT NULL AND $8) AS can_remove
        FROM warehouse w JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.id) AND g.member_id=$2
        LEFT JOIN warehouse_grant old ON (old.org_id,old.warehouse_id)=(w.org_id,w.id) AND old.member_id=$3
        WHERE w.org_id=$1 AND NOT w.system_managed AND (w.enabled OR old.member_id IS NOT NULL)
        AND ($4='' OR strpos(lower(w.code),lower($4))>0 OR strpos(lower(w.name),lower($4))>0) AND ($5::uuid IS NULL OR w.id>$5)
        ORDER BY w.id LIMIT $6").bind(org).bind(actor.member_id).bind(f.member_id).bind(search).bind(after).bind(limit+1).bind(own).bind(complete).fetch_all(&mut *tx).await?;
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last()
            .map(|r| cursor::encode(&app.cursor_key, scope, r.id))
    } else {
        None
    };
    let mut cost_actions = Vec::new();
    if actor.cost_access && !own && target.as_ref().is_none_or(|m| !m.cost_access) {
        cost_actions.push("grant");
    }
    if target.as_ref().is_some_and(|m| m.cost_access) {
        cost_actions.push("revoke");
    }
    let roles = model::role_options(&actor, target.as_ref(), admins);
    tx.commit().await?;
    Ok(Json(
        json!({"org_id":org,"member_id":f.member_id,"member_version":target_version,"role_options":roles,"cost_actions":cost_actions,
        "warehouse_options":{"items":rows,"next_cursor":next},"read_at":Utc::now()}),
    ))
}

pub(super) async fn create(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Body<model::Create>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let cmd = command(&headers, &user, &ids)?;
    let input = body.map_err(|_| Error::Invalid)?.0;
    let issuer = input.issuer.clone();
    let subject = input.subject;
    let org = cmd.org;
    let reply = model::create(&app.db, cmd, input, || async {
        app.accounts
            .eligible_member(&issuer, subject, org, &ids.id)
            .await
            .map_err(|_| psi_application::command::Error::SubjectUnavailable)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(reply)))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Roles {
    roles: Vec<String>,
    expected_version: i64,
    reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Warehouses {
    warehouse_ids: Vec<Uuid>,
    expected_version: i64,
    reason: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Toggle {
    enabled: bool,
    expected_version: i64,
    reason: String,
}
#[derive(Clone, Copy)]
pub(super) enum Flag {
    Status,
    Cost,
}

pub(super) async fn change_roles(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body<Roles>,
) -> Result<Json<Value>, Error> {
    let body = body.map_err(|_| Error::Invalid)?.0;
    Ok(Json(
        model::update(
            &app.db,
            command(&headers, &user, &ids)?,
            id.parse().map_err(|_| Error::Invalid)?,
            body.expected_version,
            &body.reason,
            Change::Roles(body.roles),
        )
        .await?,
    ))
}
pub(super) async fn change_warehouses(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body<Warehouses>,
) -> Result<Json<Value>, Error> {
    let body = body.map_err(|_| Error::Invalid)?.0;
    Ok(Json(
        model::update(
            &app.db,
            command(&headers, &user, &ids)?,
            id.parse().map_err(|_| Error::Invalid)?,
            body.expected_version,
            &body.reason,
            Change::Warehouses(body.warehouse_ids),
        )
        .await?,
    ))
}
pub(super) async fn change_flag(
    State(app): State<App>,
    Extension(user): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Extension(flag): Extension<Flag>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body<Toggle>,
) -> Result<Json<Value>, Error> {
    let body = body.map_err(|_| Error::Invalid)?.0;
    let change = match flag {
        Flag::Status => Change::Status(body.enabled),
        Flag::Cost => Change::Cost(body.enabled),
    };
    Ok(Json(
        model::update(
            &app.db,
            command(&headers, &user, &ids)?,
            id.parse().map_err(|_| Error::Invalid)?,
            body.expected_version,
            &body.reason,
            change,
        )
        .await?,
    ))
}
