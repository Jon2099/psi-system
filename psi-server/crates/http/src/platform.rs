use super::{App, Error, Page, RequestIds, page_response, page_start};
use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, Request, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use psi_application::{
    command::Command,
    members::platform::{self, AdminBinding, Binding, BindingMode, Check, CreateOrganization},
};
use psi_grpc::{AuthError, User};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes(app: &App) -> Router<App> {
    Router::new()
        .route(
            "/api/v1/platform/organizations",
            get(organizations).post(create_organization),
        )
        .route("/api/v1/platform/organizations/{org}", get(detail))
        .route(
            "/api/v1/platform/organizations/{org}/administrator",
            post(bind),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize))
}

async fn authorize(
    State(app): State<App>,
    mut request: Request,
    next: Next,
) -> Result<Response, Error> {
    if !app.clock.healthy() {
        return Err(Error::ClockUntrusted);
    }
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Error::Unauthenticated)?;
    let actor = app
        .accounts
        .organization_admin(token)
        .await
        .map_err(|error| match error {
            AuthError::Invalid => Error::Unauthenticated,
            AuthError::Unavailable => Error::Unavailable,
        })?
        .ok_or(Error::Denied)?;
    if request.headers().contains_key("x-org-id") {
        return Err(Error::Invalid);
    }
    request.extensions_mut().insert(Arc::new(actor));
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    q: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

async fn organizations(
    State(app): State<App>,
    Extension(actor): Extension<Arc<User>>,
    query: Result<Query<Filter>, QueryRejection>,
) -> Result<Json<Value>, Error> {
    let Query(filter) = query.map_err(|_| Error::Invalid)?;
    let search = filter.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    if search.is_some_and(|q| q.chars().count() > 128) {
        return Err(Error::Invalid);
    }
    let key = json!(["platform.organizations", search]).to_string();
    let (limit, after, scope) = page_start(
        &app,
        &actor,
        &key,
        None,
        Page {
            limit: filter.limit,
            cursor: filter.cursor,
        },
    )?;
    let rows = platform::organizations(&app.db, after, search, limit + 1).await?;
    Ok(page_response(&app, rows, limit, scope, |row| row.org_id))
}

async fn bindings(app: &App, org: Uuid) -> Result<Vec<AdminBinding>, Error> {
    let mut db = app.db.acquire().await?;
    Ok(platform::admin_bindings(&mut db, org).await?)
}

async fn mode(
    app: &App,
    actor: &User,
    org: Uuid,
    admins: &[AdminBinding],
    request: &str,
) -> Result<Option<BindingMode>, Error> {
    if admins.is_empty() {
        return Ok(Some(BindingMode::First));
    }
    for admin in admins.iter().filter(|admin| admin.enabled) {
        // Other issuers' account states cannot be attested by this account service.
        if admin.issuer != actor.iss {
            return Ok(Some(BindingMode::Additional));
        }
        let subject = Uuid::parse_str(&admin.subject).map_err(|_| Error::Unavailable)?;
        if app
            .accounts
            .eligible_member(&admin.issuer, subject, org, request)
            .await
            .map_err(|_| Error::Unavailable)?
        {
            return Ok(Some(BindingMode::Additional));
        }
    }
    Ok(Some(BindingMode::Recovery))
}

async fn detail(
    State(app): State<App>,
    Extension(actor): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(org): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let organization = platform::organization(&app.db, org).await?;
    let admins = bindings(&app, org).await?;
    Ok(Json(
        json!({"organization":organization,"allowed_mode":mode(&app, &actor, org, &admins, &ids.id).await?}),
    ))
}

async fn bind(
    State(app): State<App>,
    Extension(actor): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    Path(org): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<Binding>, JsonRejection>,
) -> Result<Json<Value>, Error> {
    let Json(input) = body.map_err(|_| Error::Invalid)?;
    if org.is_nil()
        || input.subject.is_nil()
        || !(1..=500).contains(&input.reason.trim().chars().count())
    {
        return Err(Error::Invalid);
    }
    let check = async {
        let admins = bindings(&app, org).await?;
        let mode = mode(&app, &actor, org, &admins, &ids.id).await?;
        let target_eligible = if mode == Some(input.mode) {
            app.accounts
                .eligible_member(&actor.iss, input.subject, org, &ids.id)
                .await
                .map_err(|_| Error::Unavailable)?
        } else {
            false
        };
        Ok::<_, Error>(Check {
            admins,
            mode,
            target_eligible,
        })
    }
    .await;
    let check = check.map_err(|_| psi_application::command::Error::SubjectUnavailable);
    let command = command(&actor, &ids, org, &headers)?;
    Ok(Json(platform::bind(&app.db, command, input, check).await?))
}

fn command<'a>(
    actor: &'a User,
    ids: &'a RequestIds,
    org: Uuid,
    headers: &'a HeaderMap,
) -> Result<Command<'a>, Error> {
    let key = idempotency_key(headers)?;
    Ok(Command {
        org,
        issuer: &actor.iss,
        subject: actor.sub,
        key,
        request_id: &ids.id,
        correlation_id: ids.correlation.as_deref(),
    })
}

fn idempotency_key(headers: &HeaderMap) -> Result<&str, Error> {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|key| {
            (1..=128).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or(Error::Invalid)
}

async fn create_organization(
    State(app): State<App>,
    Extension(actor): Extension<Arc<User>>,
    Extension(ids): Extension<RequestIds>,
    headers: HeaderMap,
    body: Result<Json<CreateOrganization>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let Json(input) = body.map_err(|_| Error::Invalid)?;
    let command = command(&actor, &ids, input.org_id, &headers)?;
    Ok((
        StatusCode::CREATED,
        Json(platform::create_organization(&app.db, command, input).await?),
    ))
}
