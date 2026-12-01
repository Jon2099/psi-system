use crate::{
    App, Failure, Reply,
    admin::{Command, authorize, reason, version},
};
use account_identity::{constant_eq, random_token, sha256};
use account_storage::{Audit, now};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, post, put},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use std::collections::BTreeSet;
use url::Url;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/admin/v1/clients", get(list).post(create))
        .route("/admin/v1/clients/:client_id", get(detail).put(update))
        .route("/admin/v1/clients/:client_id/secret", post(rotate))
        .route("/admin/v1/clients/:client_id/redirect-uris", put(redirects))
        .route(
            "/admin/v1/clients/:client_id/post-logout-redirect-uris",
            put(logout_redirects),
        )
        .route(
            "/admin/v1/clients/:client_id/audiences/:audience",
            put(audience),
        )
}

pub fn reserved_workload(id: &str) -> bool {
    matches!(id, crate::delegation::WORKER | crate::delegation::GATEWAY)
}

fn managed_audience(audience: &str) -> bool {
    matches!(
        audience,
        crate::admin::ADMIN_AUDIENCE | crate::delegation::ROOT
    )
}

pub fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn https_uri(uri: &str) -> bool {
    uri.len() <= 2048
        && uri.is_ascii()
        && !uri
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        && !uri.contains(['*', '\\'])
        && Url::parse(uri).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

pub fn login_uri(uri: &str) -> bool {
    https_uri(uri)
        && Url::parse(uri).is_ok_and(|url| {
            !url.query_pairs()
                .any(|(key, _)| matches!(key.as_ref(), "code" | "state" | "error" | "iss"))
        })
}

fn logout_uri(uri: &str) -> bool {
    https_uri(uri)
        && Url::parse(uri).is_ok_and(|url| !url.query_pairs().any(|(key, _)| key == "state"))
}

#[derive(FromRow, Serialize)]
pub struct Client {
    pub client_id: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub allow_refresh: bool,
    pub version: i64,
    #[serde(skip)]
    secret_hash: Option<String>,
    #[serde(skip)]
    previous_secret_hash: Option<String>,
    pub previous_secret_expires_at: Option<DateTime<Utc>>,
}

impl Client {
    pub fn valid_secret(&self, secret: Option<&str>, now: DateTime<Utc>) -> bool {
        if self.kind == "public" {
            return secret.is_none();
        }
        let Some(secret) = secret.filter(|value| account_identity::is_token(value)) else {
            return false;
        };
        let hashed = hex::encode(sha256(secret));
        let current = self
            .secret_hash
            .as_ref()
            .is_some_and(|expected| constant_eq(hashed.as_bytes(), expected.as_bytes()));
        let previous = self.previous_secret_hash.as_ref().is_some_and(|expected| {
            constant_eq(hashed.as_bytes(), expected.as_bytes())
                && self.previous_secret_expires_at.is_some_and(|exp| now < exp)
        });
        current || previous
    }
}

pub enum Lock {
    None,
    Share,
    Update,
}

pub async fn lookup(db: &mut PgConnection, id: &str, lock: Lock) -> sqlx::Result<Option<Client>> {
    let suffix = match lock {
        Lock::None => "",
        Lock::Share => " for share",
        Lock::Update => " for update",
    };
    sqlx::query_as(&format!("select client_id,name,kind,enabled,allow_refresh,version,secret_hash,
        previous_secret_hash,previous_secret_expires_at from oauth_client where client_id=$1{suffix}"))
        .bind(id).fetch_optional(db).await
}

async fn metadata(db: &mut PgConnection, client: Client) -> Reply<Value> {
    let redirects: Vec<String> = sqlx::query_scalar(
        "select redirect_uri from client_redirect where client_id=$1 order by redirect_uri",
    )
    .bind(&client.client_id)
    .fetch_all(&mut *db)
    .await?;
    let logout: Vec<String> = sqlx::query_scalar("select redirect_uri from client_post_logout_redirect where client_id=$1 order by redirect_uri")
        .bind(&client.client_id).fetch_all(&mut *db).await?;
    let audiences: Vec<(String, bool)> = sqlx::query_as(
        "select audience,enabled from client_audience where client_id=$1 order by audience",
    )
    .bind(&client.client_id)
    .fetch_all(db)
    .await?;
    let mut result = json!(client);
    result["redirect_uris"] = json!(redirects);
    result["post_logout_redirect_uris"] = json!(logout);
    result["audiences"] = json!(
        audiences
            .into_iter()
            .map(|(aud, enabled)| json!({"audience":aud,"enabled":enabled}))
            .collect::<Vec<_>>()
    );
    Ok(result)
}

fn absent() -> Failure {
    Failure::api(404, "CLIENT_NOT_FOUND")
}

#[derive(Deserialize)]
struct Page {
    limit: Option<i64>,
    cursor: Option<String>,
}

async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Reply<Json<Value>> {
    let mut tx = app.db.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await?;
    authorize(&app, &mut tx, &headers, &["account.read", "client.write"]).await?;
    let limit = page.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) || page.cursor.as_deref().is_some_and(|id| !identifier(id)) {
        return Err(Failure::api(400, "INVALID_FILTER"));
    }
    let mut rows: Vec<Client> = sqlx::query_as("select client_id,name,kind,enabled,allow_refresh,version,secret_hash,
        previous_secret_hash,previous_secret_expires_at from oauth_client
        where ($1::text is null or client_id collate \"C\">$1) order by client_id collate \"C\" limit $2")
        .bind(page.cursor).bind(limit+1).fetch_all(&mut *tx).await?;
    let has_more = rows.len() > limit as usize;
    if has_more {
        rows.pop();
    }
    let next = rows
        .last()
        .filter(|_| has_more)
        .map(|client| client.client_id.clone());
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        items.push(metadata(&mut tx, row).await?);
    }
    Ok(Json(json!({"items":items,"next_cursor":next})))
}

async fn detail(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Reply<Json<Value>> {
    let mut tx = app.db.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await?;
    authorize(&app, &mut tx, &headers, &["account.read", "client.write"]).await?;
    let row = lookup(&mut tx, &id, Lock::None).await?.ok_or(absent())?;
    Ok(Json(metadata(&mut tx, row).await?))
}

#[derive(Serialize, Deserialize)]
struct Create {
    client_id: String,
    name: String,
    kind: String,
    redirect_uris: Vec<String>,
    #[serde(default)]
    post_logout_redirect_uris: Vec<String>,
    audiences: Vec<String>,
    allow_refresh: bool,
}

fn required_name(value: &str) -> Reply<&str> {
    let value = value.trim();
    if !(1..=128).contains(&value.chars().count()) || value.chars().any(char::is_control) {
        return Err(Failure::api(422, "INVALID_CLIENT_NAME"));
    }
    Ok(value)
}

fn unique(items: &[String]) -> bool {
    items.len() <= 100 && items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

fn check_uris(items: &[String], logout: bool) -> Reply<()> {
    let validate = if logout { logout_uri } else { login_uri };
    if !unique(items) || (!logout && items.is_empty()) || !items.iter().all(|uri| validate(uri)) {
        return Err(Failure::api(422, "INVALID_REDIRECT_URIS"));
    }
    Ok(())
}

pub async fn set_uris(
    db: &mut PgConnection,
    id: &str,
    items: &[String],
    logout: bool,
) -> Reply<()> {
    check_uris(items, logout)?;
    let table = if logout {
        "client_post_logout_redirect"
    } else {
        "client_redirect"
    };
    sqlx::query(&format!("delete from {table} where client_id=$1"))
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query(&format!(
        "insert into {table}(client_id,redirect_uri) select $1,unnest($2::text[])"
    ))
    .bind(id)
    .bind(items)
    .execute(db)
    .await?;
    Ok(())
}

async fn audit_client(
    command: &mut Command,
    action: &str,
    id: &str,
    reason: Option<&str>,
    detail: Value,
) -> Reply<()> {
    let mut audit = Audit::new(action, Some(command.actor), None);
    audit.target = Some(("oauth_client", id));
    audit.reason = reason;
    audit.detail = detail;
    audit.insert(&mut command.tx).await?;
    Ok(())
}

async fn create(State(app): State<App>, headers: HeaderMap, Json(body): Json<Create>) -> Reply {
    let mut cmd = Command::start(
        &app,
        &headers,
        "client.write",
        "client.create",
        &json!(body),
    )
    .await?;
    if let Some(response) = cmd.replay().await? {
        return Ok(response);
    }
    let id = &body.client_id;
    let name = required_name(&body.name)?;
    if !identifier(id)
        || reserved_workload(id)
        || !matches!(body.kind.as_str(), "public" | "confidential")
        || body.audiences.is_empty()
        || !unique(&body.audiences)
        || !body
            .audiences
            .iter()
            .all(|aud| app.resources.values().any(|allowed| allowed == aud))
    {
        return Err(Failure::api(422, "INVALID_CLIENT"));
    }
    if body.audiences.iter().any(|aud| managed_audience(aud)) {
        return Err(Failure::api(403, "CLIENT_MANAGED_BY_OPERATOR"));
    }
    let secret = (body.kind == "confidential").then(random_token);
    let row: Option<Client> = sqlx::query_as(
        "insert into oauth_client(client_id,name,kind,secret_hash,allow_refresh)
        values($1,$2,$3,$4,$5) on conflict do nothing returning *",
    )
    .bind(id)
    .bind(name)
    .bind(&body.kind)
    .bind(secret.as_ref().map(|s| hex::encode(sha256(s))))
    .bind(body.allow_refresh)
    .fetch_optional(&mut *cmd.tx)
    .await?;
    let row = row.ok_or_else(|| Failure::api(409, "CLIENT_EXISTS"))?;
    set_uris(&mut cmd.tx, id, &body.redirect_uris, false).await?;
    set_uris(&mut cmd.tx, id, &body.post_logout_redirect_uris, true).await?;
    sqlx::query("insert into client_audience(client_id,audience) select $1,unnest($2::text[])")
        .bind(id)
        .bind(&body.audiences)
        .execute(&mut *cmd.tx)
        .await?;
    audit_client(
        &mut cmd,
        "client_config",
        id,
        None,
        json!({"version":1,"kind":body.kind}),
    )
    .await?;
    let result = metadata(&mut cmd.tx, row).await?;
    if let Some(secret) = secret {
        let mut first = result.clone();
        first["client_secret"] = json!(secret);
        return cmd.finish_secret(None, 201, &first, 201, &result).await;
    }
    cmd.finish(None, 201, result).await
}

async fn checked(cmd: &mut Command, id: &str, expected_version: i64) -> Reply<Client> {
    if reserved_workload(id) {
        return Err(Failure::api(403, "WORKLOAD_MANAGED_BY_OPERATOR"));
    }
    let row = lookup(&mut cmd.tx, id, Lock::Update)
        .await?
        .ok_or(absent())?;
    let managed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM client_audience
        WHERE client_id=$1 AND audience IN ($2,$3))",
    )
    .bind(id)
    .bind(crate::admin::ADMIN_AUDIENCE)
    .bind(crate::delegation::ROOT)
    .fetch_one(&mut *cmd.tx)
    .await?;
    if managed {
        return Err(Failure::api(403, "CLIENT_MANAGED_BY_OPERATOR"));
    }
    version(row.version, expected_version)?;
    Ok(row)
}

#[derive(Serialize, Deserialize)]
struct Update {
    name: String,
    enabled: bool,
    allow_refresh: bool,
    expected_version: i64,
}

async fn update(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Update>,
) -> Reply {
    let mut cmd = Command::start(
        &app,
        &headers,
        "client.write",
        "client.update",
        &json!([id, body]),
    )
    .await?;
    if let Some(response) = cmd.replay().await? {
        return Ok(response);
    }
    checked(&mut cmd, &id, body.expected_version).await?;
    let name = required_name(&body.name)?;
    let row = sqlx::query_as(
        "update oauth_client set name=$2,enabled=$3,allow_refresh=$4,version=version+1
        where client_id=$1 returning *",
    )
    .bind(&id)
    .bind(name)
    .bind(body.enabled)
    .bind(body.allow_refresh)
    .fetch_one(&mut *cmd.tx)
    .await?;
    if !body.enabled {
        revoke_audiences(&mut cmd.tx, &id, None).await?;
    }
    audit_client(&mut cmd, "client_config", &id, None,
        json!({"version":body.expected_version+1,"enabled":body.enabled,"allow_refresh":body.allow_refresh})).await?;
    let result = metadata(&mut cmd.tx, row).await?;
    cmd.finish(None, 200, result).await
}

async fn revoke_audiences(db: &mut PgConnection, id: &str, audience: Option<&str>) -> Reply<()> {
    sqlx::query("update oauth_grant set revoked_at=clock_timestamp() where client_id=$1 and revoked_at is null
        and ($2::text is null or audience=$2)").bind(id).bind(audience).execute(db).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Rotate {
    expected_version: i64,
    mode: Option<String>,
    reason: Option<String>,
}

async fn rotate(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Rotate>,
) -> Reply {
    let mut cmd = Command::start(
        &app,
        &headers,
        "client.write",
        "client.rotate",
        &json!([id, body]),
    )
    .await?;
    if let Some(response) = cmd.replay().await? {
        return Ok(response);
    }
    let row = checked(&mut cmd, &id, body.expected_version).await?;
    if row.kind != "confidential" {
        return Err(Failure::api(422, "CLIENT_IS_PUBLIC"));
    }
    let mode = body.mode.as_deref().unwrap_or("normal");
    let reason = body.reason.as_deref().map(reason).transpose()?;
    let clock = now(&mut cmd.tx).await?;
    let (previous, expires) = match mode {
        "normal" => {
            if let Some(exp) = row.previous_secret_expires_at.filter(|exp| clock < *exp) {
                return Ok(crate::json_response(
                    409,
                    json!({"code":"SECRET_GRACE_ACTIVE","previous_secret_expires_at":exp}),
                ));
            }
            (row.secret_hash, Some(clock + Duration::hours(24)))
        }
        "emergency" if reason.is_some() => (None, None),
        _ => return Err(Failure::api(422, "INVALID_ROTATION")),
    };
    let secret = random_token();
    sqlx::query("update oauth_client set secret_hash=$2,previous_secret_hash=$3,previous_secret_expires_at=$4,
        version=version+1 where client_id=$1")
        .bind(&id).bind(hex::encode(sha256(&secret))).bind(previous).bind(expires).execute(&mut *cmd.tx).await?;
    let replay = json!({"client_id":id,"version":row.version+1,"mode":mode,"previous_secret_expires_at":expires});
    audit_client(&mut cmd, "client_config", &id, reason, replay.clone()).await?;
    let mut first = replay.clone();
    first["client_secret"] = json!(secret);
    cmd.finish_secret(None, 200, &first, 200, &replay).await
}

#[derive(Serialize, Deserialize)]
struct Redirects {
    expected_version: i64,
    redirect_uris: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct LogoutRedirects {
    expected_version: i64,
    post_logout_redirect_uris: Vec<String>,
}

async fn redirects(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Redirects>,
) -> Reply {
    change_uris(
        &app,
        &headers,
        &id,
        body.expected_version,
        body.redirect_uris,
        false,
    )
    .await
}

async fn logout_redirects(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<LogoutRedirects>,
) -> Reply {
    change_uris(
        &app,
        &headers,
        &id,
        body.expected_version,
        body.post_logout_redirect_uris,
        true,
    )
    .await
}

async fn change_uris(
    app: &App,
    headers: &HeaderMap,
    id: &str,
    expected: i64,
    uris: Vec<String>,
    logout: bool,
) -> Reply {
    let (operation, key) = if logout {
        ("client.logout_redirects", "post_logout_redirect_uris")
    } else {
        ("client.redirects", "redirect_uris")
    };
    let mut cmd = Command::start(
        app,
        headers,
        "client.write",
        operation,
        &json!([id, expected, uris]),
    )
    .await?;
    if let Some(response) = cmd.replay().await? {
        return Ok(response);
    }
    checked(&mut cmd, id, expected).await?;
    set_uris(&mut cmd.tx, id, &uris, logout).await?;
    sqlx::query("update oauth_client set version=version+1 where client_id=$1")
        .bind(id)
        .execute(&mut *cmd.tx)
        .await?;
    audit_client(
        &mut cmd,
        "client_config",
        id,
        None,
        json!({"version":expected+1,"operation":operation,"count":uris.len()}),
    )
    .await?;
    cmd.finish(
        None,
        200,
        json!({"client_id":id,"version":expected+1,key:uris}),
    )
    .await
}

#[derive(Serialize, Deserialize)]
struct Audience {
    expected_version: i64,
    enabled: bool,
}

async fn audience(
    State(app): State<App>,
    headers: HeaderMap,
    Path((id, audience)): Path<(String, String)>,
    Json(body): Json<Audience>,
) -> Reply {
    let mut cmd = Command::start(
        &app,
        &headers,
        "client.write",
        "client.audience",
        &json!([id, audience, body]),
    )
    .await?;
    if let Some(response) = cmd.replay().await? {
        return Ok(response);
    }
    checked(&mut cmd, &id, body.expected_version).await?;
    if managed_audience(&audience) {
        return Err(Failure::api(403, "CLIENT_MANAGED_BY_OPERATOR"));
    }
    if !app.resources.values().any(|aud| aud == &audience) {
        return Err(Failure::api(422, "INVALID_AUDIENCE"));
    }
    sqlx::query(
        "insert into client_audience(client_id,audience,enabled) values($1,$2,$3)
        on conflict(client_id,audience) do update set enabled=excluded.enabled",
    )
    .bind(&id)
    .bind(&audience)
    .bind(body.enabled)
    .execute(&mut *cmd.tx)
    .await?;
    if !body.enabled {
        revoke_audiences(&mut cmd.tx, &id, Some(&audience)).await?;
    }
    sqlx::query("update oauth_client set version=version+1 where client_id=$1")
        .bind(&id)
        .execute(&mut *cmd.tx)
        .await?;
    let result = json!({"client_id":id,"audience":audience,"enabled":body.enabled,"version":body.expected_version+1});
    audit_client(&mut cmd, "audience_config", &id, None, result.clone()).await?;
    cmd.finish(None, 200, result).await
}
