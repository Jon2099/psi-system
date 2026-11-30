use crate::{App, Failure, Reply, json_response};
use account_identity::{digest, is_token, login_name, password_allowed, random_token, sha256};
use account_oidc::AccessClaims;
use account_storage::{Account, Audit, account, now, revoke_sessions};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
    response::IntoResponse,
    routing::{get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Duration;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

pub const ORGANIZATION_SCOPE: &str = "organization.admin";

pub const ADMIN_AUDIENCE: &str = "psi-account-admin";

pub fn platform_scope(scope: &str) -> bool {
    matches!(scope, "openid" | "offline_access" | ORGANIZATION_SCOPE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authority {
    Platform,
    AccountOperator,
    Business,
}

impl Authority {
    pub fn for_request(audience: &str, mut scopes: impl Iterator<Item = impl AsRef<str>>) -> Self {
        if audience != ADMIN_AUDIENCE {
            Self::Business
        } else if scopes.any(|scope| scope.as_ref() == ORGANIZATION_SCOPE) {
            Self::Platform
        } else {
            Self::AccountOperator
        }
    }

    pub fn database_value(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::AccountOperator => "account_operator",
            Self::Business => "business",
        }
    }
}

pub async fn audience_allowed(
    db: &mut PgConnection,
    subject: Uuid,
    authority: Authority,
) -> Reply<bool> {
    Ok(sqlx::query_scalar(
        "select case when $2='business' then
           not exists(select 1 from account_admin where account_id=$1 and revoked_at is null and authority='platform')
         else exists(select 1 from account_admin where account_id=$1 and revoked_at is null and authority=$2) end",
    ).bind(subject).bind(authority.database_value()).fetch_one(db).await?)
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/admin/v1/me/access", get(access))
        .route(
            "/admin/v1/organization-admin-candidate",
            get(organization_admin_candidate),
        )
        .route("/admin/v1/accounts", get(list).post(create))
        .route("/admin/v1/accounts/:sub", get(detail))
        .route("/admin/v1/accounts/:sub/status", put(status))
        .route("/admin/v1/accounts/:sub/login-name", put(rename))
        .route(
            "/admin/v1/accounts/:sub/activation-tickets",
            post(activation_ticket),
        )
        .route(
            "/admin/v1/accounts/:sub/password-reset-tickets",
            post(reset_ticket),
        )
        .route(
            "/admin/v1/accounts/:sub/ticket-deliveries/:reference/retry",
            post(crate::delivery::retry),
        )
        .route("/activation/complete", post(activate))
        .route("/password/reset/complete", post(reset))
        .route("/me/password", put(change_password))
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (mode, token) = header.split_once(' ')?;
    mode.eq_ignore_ascii_case("Bearer").then_some(token)
}

pub async fn authorize(
    app: &App,
    db: &mut PgConnection,
    headers: &HeaderMap,
    permissions: &[&str],
) -> Reply<AccessClaims> {
    authorize_token(app, db, bearer(headers), permissions).await
}

pub async fn authorize_token(
    app: &App,
    db: &mut PgConnection,
    token: Option<&str>,
    permissions: &[&str],
) -> Reply<AccessClaims> {
    let claims = token
        .and_then(|token| app.keys.verify_access(token, &app.issuer, ADMIN_AUDIENCE))
        .ok_or_else(|| Failure::api(401, "UNAUTHENTICATED"))?;
    if !crate::token::active(db, &claims).await? {
        return Err(Failure::api(401, "UNAUTHENTICATED"));
    }
    let authority = Authority::for_request(&claims.aud, claims.scope.split_ascii_whitespace());
    if (authority == Authority::Platform
        && !permissions.is_empty()
        && permissions != [ORGANIZATION_SCOPE])
        || (authority == Authority::AccountOperator && permissions.contains(&ORGANIZATION_SCOPE))
        || (!permissions.is_empty()
            && !claims
                .scope
                .split_ascii_whitespace()
                .any(|scope| permissions.contains(&scope)))
    {
        return Err(Failure::api(403, "FORBIDDEN"));
    }
    Ok(claims)
}

async fn access(State(app): State<App>, headers: HeaderMap) -> Reply<Json<Value>> {
    let mut db = app.db.acquire().await?;
    let claims = authorize(&app, &mut db, &headers, &[]).await?;
    let mut capabilities = Vec::new();
    let authority = Authority::for_request(&claims.aud, claims.scope.split_ascii_whitespace());
    for scope in claims.scope.split_ascii_whitespace() {
        match scope {
            "account.read" if authority == Authority::AccountOperator => {
                capabilities.push("account.directory.read")
            }
            "account.admin" if authority == Authority::AccountOperator => capabilities.extend([
                "account.create",
                "account.status.write",
                "account.activation.issue",
                "account.password_reset.issue",
                "account.login_name.write",
            ]),
            "client.write" if authority == Authority::AccountOperator => {
                capabilities.push("client.write")
            }
            ORGANIZATION_SCOPE => capabilities.push(ORGANIZATION_SCOPE),
            _ => {}
        }
    }
    if app.delivery.is_some() && capabilities.contains(&"account.create") {
        capabilities.push("account.ticket.delivery.external");
    }
    let read_at = now(&mut db).await?;
    Ok(Json(
        json!({"issuer": app.issuer, "sub":claims.sub,"capabilities":capabilities,"read_at":read_at}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateFilter {
    login_name: String,
}

async fn organization_admin_candidate(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filter): Query<CandidateFilter>,
) -> Reply<Json<Value>> {
    let mut db = app.db.acquire().await?;
    authorize(&app, &mut db, &headers, &[ORGANIZATION_SCOPE]).await?;
    let (_, key) =
        login_name(&filter.login_name).ok_or_else(|| Failure::api(400, "INVALID_FILTER"))?;
    let target: Option<(Uuid, String)> = sqlx::query_as(
        "select a.id,a.login_name from account a where a.login_key=$1
        and a.status='active' and a.activated_at is not null
        and not exists(select 1 from account_admin p where p.account_id=a.id and p.revoked_at is null and p.authority='platform')",
    ).bind(key).fetch_optional(&mut *db).await?;
    let (sub, login_name) = target.ok_or_else(not_found)?;
    Ok(Json(json!({"sub":sub,"login_name":login_name})))
}

pub fn details(app: &App, account: &Account) -> Value {
    let mut body = json!(account);
    body["issuer"] = json!(app.issuer);
    body
}

async fn detail(
    State(app): State<App>,
    headers: HeaderMap,
    Path(sub): Path<Uuid>,
) -> Reply<Json<Value>> {
    let mut db = app.db.acquire().await?;
    authorize(&app, &mut db, &headers, &["account.read"]).await?;
    let account = account(&mut db, sub, false).await?.ok_or(not_found())?;
    Ok(Json(details(&app, &account)))
}

#[derive(Default, Deserialize)]
struct Filters {
    status: Option<String>,
    login_name: Option<String>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    actor: Uuid,
    after: Uuid,
    expiry: i64,
    status: Option<String>,
    login: Option<String>,
}

async fn list(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filters): Query<Filters>,
) -> Reply<Json<Value>> {
    let mut db = app.db.acquire().await?;
    let claims = authorize(&app, &mut db, &headers, &["account.read"]).await?;
    let read_at = now(&mut db).await?;
    let limit = filters.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) || filters.status.as_deref().is_some_and(|s| !valid_status(s)) {
        return Err(Failure::api(400, "INVALID_FILTER"));
    }
    let login = filters
        .login_name
        .as_deref()
        .map(|s| {
            login_name(s)
                .map(|(_, key)| key)
                .ok_or_else(|| Failure::api(400, "INVALID_FILTER"))
        })
        .transpose()?;
    let after = if let Some(raw) = filters.cursor {
        let invalid = || Failure::api(400, "INVALID_CURSOR");
        let (body, tag) = raw.split_once('.').ok_or_else(invalid)?;
        let tag = URL_SAFE_NO_PAD.decode(tag).map_err(|_| invalid())?;
        let expected = digest(
            &app.hmac,
            "admin-list-cursor",
            &[&app.issuer, "psi-account-admin", body],
        );
        if !account_identity::constant_eq(&tag, &expected) {
            return Err(invalid());
        }
        let data = URL_SAFE_NO_PAD.decode(body).map_err(|_| invalid())?;
        let cursor: Cursor = serde_json::from_slice(&data).map_err(|_| invalid())?;
        if cursor.actor != claims.sub || cursor.status != filters.status || cursor.login != login {
            return Err(invalid());
        }
        if cursor.expiry <= read_at.timestamp() {
            return Err(Failure::api(410, "CURSOR_EXPIRED"));
        }
        Some(cursor.after)
    } else {
        None
    };
    let mut rows: Vec<Account> = sqlx::query_as(
        "select id,login_name,status,version,created_at,activated_at
        from account where ($1::uuid is null or id>$1) and ($2::text is null or status=$2)
        and ($3::text is null or login_key=$3) order by id limit $4",
    )
    .bind(after)
    .bind(&filters.status)
    .bind(&login)
    .bind(limit + 1)
    .fetch_all(&mut *db)
    .await?;
    let mut next_cursor = None;
    if rows.len() > limit as usize {
        rows.pop();
        let cursor = Cursor {
            actor: claims.sub,
            after: rows.last().expect("limit is positive").id,
            expiry: read_at.timestamp() + 300,
            status: filters.status,
            login,
        };
        let body =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("serializable cursor"));
        let tag = URL_SAFE_NO_PAD.encode(digest(
            &app.hmac,
            "admin-list-cursor",
            &[&app.issuer, "psi-account-admin", &body],
        ));
        next_cursor = Some(format!("{body}.{tag}"));
    }
    let items = rows
        .into_iter()
        .map(|row| {
            json!({"issuer":app.issuer,"sub":row.id,
        "login_name":row.login_name,"status":row.status,"created_at":row.created_at})
        })
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"items":items,"next_cursor":next_cursor,"read_at":read_at}),
    ))
}

pub struct Command {
    pub tx: Transaction<'static, Postgres>,
    pub actor: Uuid,
    operation: &'static str,
    key: String,
    hash: Vec<u8>,
}

impl Command {
    pub async fn start(
        app: &App,
        headers: &HeaderMap,
        permission: &str,
        operation: &'static str,
        input: &Value,
    ) -> Reply<Self> {
        let mut tx = app.db.begin().await?;
        let claims = authorize(app, &mut tx, headers, &[permission]).await?;
        let key = headers
            .get("idempotency-key")
            .and_then(|h| h.to_str().ok())
            .filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| Failure::api(400, "INVALID_IDEMPOTENCY_KEY"))?;
        let command_digest = digest(
            &app.hmac,
            "admin-command-lock",
            &[&claims.sub.to_string(), operation, key],
        );
        let lock = i64::from_be_bytes(command_digest[..8].try_into().expect("eight bytes"));
        sqlx::query("select pg_advisory_xact_lock($1)")
            .bind(lock)
            .execute(&mut *tx)
            .await?;
        authorize(app, &mut tx, headers, &[permission]).await?;
        let hash = digest(&app.hmac, "admin-command-request", &[&input.to_string()]);
        Ok(Self {
            tx,
            actor: claims.sub,
            operation,
            key: key.to_owned(),
            hash,
        })
    }

    pub async fn replay(&mut self) -> Reply<Option<axum::response::Response>> {
        let row: Option<(Option<Vec<u8>>, i32, Value)> = sqlx::query_as(
            "select request_hash,response_status,response_body from admin_command
            where actor_id=$1 and operation=$2 and idem_key=$3",
        )
        .bind(self.actor)
        .bind(self.operation)
        .bind(&self.key)
        .fetch_optional(&mut *self.tx)
        .await?;
        if let Some((hash, status, body)) = row {
            if hash
                .as_deref()
                .is_some_and(|h| !account_identity::constant_eq(h, &self.hash))
            {
                return Err(Failure::api(409, "IDEMPOTENCY_CONFLICT"));
            }
            return Ok(Some(json_response(status as u16, body)));
        }
        Ok(None)
    }

    pub async fn subject(&mut self, sub: Uuid) -> Reply<Account> {
        sqlx::query("select id from account where id=any($1) order by id for update")
            .bind(&[self.actor, sub][..])
            .fetch_all(&mut *self.tx)
            .await?;
        account(&mut self.tx, sub, false)
            .await?
            .ok_or_else(not_found)
    }

    pub async fn finish(self, target: Option<Uuid>, status: u16, response: Value) -> Reply {
        self.finish_secret(target, status, &response, status, &response)
            .await
    }

    pub async fn finish_secret(
        mut self,
        target: Option<Uuid>,
        status: u16,
        response: &Value,
        replay_status: u16,
        replay: &Value,
    ) -> Reply {
        sqlx::query("insert into admin_command(actor_id,operation,idem_key,request_hash,response_status,response_body,target_subject_id)
            values ($1,$2,$3,$4,$5,$6,$7)")
            .bind(self.actor).bind(self.operation).bind(&self.key).bind(&self.hash)
            .bind(i32::from(replay_status)).bind(replay).bind(target)
            .execute(&mut *self.tx).await?;
        self.tx.commit().await?;
        Ok(json_response(status, response.clone()))
    }
}

pub fn reason(value: &str) -> Reply<&str> {
    let value = value.trim();
    if !(1..=500).contains(&value.chars().count()) || value.chars().any(char::is_control) {
        return Err(Failure::api(422, "INVALID_REASON"));
    }
    Ok(value)
}

pub fn version(actual: i64, expected: i64) -> Reply<()> {
    if expected <= 0 {
        return Err(Failure::api(422, "INVALID_VERSION"));
    }
    if actual != expected {
        return Err(Failure(
            axum::http::StatusCode::CONFLICT,
            json!({"code":"VERSION_CONFLICT","current_version":actual}),
            None,
        ));
    }
    Ok(())
}

pub async fn reserve_login(db: &mut PgConnection, hmac: &[u8], key: &str) -> Reply<()> {
    let result = sqlx::query(
        "insert into login_name_reservation(name_digest) values($1) on conflict do nothing",
    )
    .bind(digest(hmac, "login-name-reservation", &[key]))
    .execute(db)
    .await?;
    if result.rows_affected() == 0 {
        return Err(Failure::api(409, "LOGIN_NAME_CONFLICT"));
    }
    Ok(())
}

pub async fn insert(db: &mut PgConnection, hmac: &[u8], name: &str) -> Reply<Account> {
    let (name, key) = login_name(name).ok_or_else(|| Failure::api(422, "INVALID_LOGIN_NAME"))?;
    reserve_login(db, hmac, &key).await?;
    Ok(sqlx::query_as(
        "insert into account(id,login_name,login_key,status) values($1,$2,$3,'active')
        returning id,login_name,status,version,created_at,activated_at",
    )
    .bind(Uuid::now_v7())
    .bind(name)
    .bind(key)
    .fetch_one(db)
    .await?)
}

#[derive(Serialize, Deserialize)]
struct Create {
    login_name: String,
}

async fn create(State(app): State<App>, headers: HeaderMap, Json(body): Json<Create>) -> Reply {
    let mut command = Command::start(
        &app,
        &headers,
        "account.admin",
        "account.create",
        &json!(body),
    )
    .await?;
    if let Some(response) = command.replay().await? {
        return Ok(response);
    }
    let result = insert(&mut command.tx, &app.name_hmac, &body.login_name).await?;
    Audit::new("account_create", Some(command.actor), Some(result.id))
        .insert(&mut command.tx)
        .await?;
    command
        .finish(Some(result.id), 201, details(&app, &result))
        .await
}

#[derive(Serialize, Deserialize)]
struct ChangeStatus {
    status: String,
    expected_version: i64,
    reason: String,
}

fn valid_status(status: &str) -> bool {
    matches!(status, "active" | "disabled")
}
fn not_found() -> Failure {
    Failure::api(404, "ACCOUNT_NOT_FOUND")
}
fn conflict() -> Failure {
    Failure::api(409, "STATE_CONFLICT")
}

async fn status(
    State(app): State<App>,
    headers: HeaderMap,
    Path(sub): Path<Uuid>,
    Json(body): Json<ChangeStatus>,
) -> Reply {
    let mut command = Command::start(
        &app,
        &headers,
        "account.admin",
        "account.status",
        &json!([sub, body]),
    )
    .await?;
    if let Some(response) = command.replay().await? {
        return Ok(response);
    }
    let reason = reason(&body.reason)?;
    if !valid_status(&body.status) {
        return Err(Failure::api(422, "INVALID_STATUS"));
    }
    let mut row = command.subject(sub).await?;
    version(row.version, body.expected_version)?;
    if row.status != body.status {
        if body.status == "disabled" {
            revoke_sessions(&mut command.tx, sub, None, None).await?;
            revoke_tickets(&mut command.tx, sub).await?;
        }
        sqlx::query("update account set status=$2,version=version+1 where id=$1")
            .bind(sub)
            .bind(&body.status)
            .execute(&mut *command.tx)
            .await?;
        let mut audit = Audit::new("account_status", Some(command.actor), Some(sub));
        audit.reason = Some(reason);
        audit.detail = json!({"from":row.status,"to":body.status,"version":row.version+1});
        audit.insert(&mut command.tx).await?;
        row.status = body.status;
        row.version += 1;
    }
    command.finish(Some(sub), 200, details(&app, &row)).await
}

#[derive(Serialize, Deserialize)]
struct Rename {
    login_name: String,
    expected_version: i64,
    reason: String,
}

async fn rename(
    State(app): State<App>,
    headers: HeaderMap,
    Path(sub): Path<Uuid>,
    Json(body): Json<Rename>,
) -> Reply {
    let mut command = Command::start(
        &app,
        &headers,
        "account.admin",
        "account.rename",
        &json!([sub, body]),
    )
    .await?;
    if let Some(response) = command.replay().await? {
        return Ok(response);
    }
    let reason = reason(&body.reason)?;
    let (name, key) =
        login_name(&body.login_name).ok_or_else(|| Failure::api(422, "INVALID_LOGIN_NAME"))?;
    let mut row = command.subject(sub).await?;
    version(row.version, body.expected_version)?;
    reserve_login(&mut command.tx, &app.name_hmac, &key).await?;
    sqlx::query("update account set login_name=$2,login_key=$3,version=version+1 where id=$1")
        .bind(sub)
        .bind(name)
        .bind(key)
        .execute(&mut *command.tx)
        .await?;
    let mut audit = Audit::new("account_rename", Some(command.actor), Some(sub));
    audit.reason = Some(account_identity::redact_login_name(reason, &row.login_name));
    audit.detail = json!({"version":row.version+1});
    audit.insert(&mut command.tx).await?;
    row.login_name = name.into();
    row.version += 1;
    command.finish(Some(sub), 200, details(&app, &row)).await
}

#[derive(Serialize, Deserialize)]
struct TicketRequest {
    expected_version: i64,
    delivery: Option<String>,
    reason: Option<String>,
}

async fn activation_ticket(
    State(app): State<App>,
    headers: HeaderMap,
    Path(sub): Path<Uuid>,
    Json(body): Json<TicketRequest>,
) -> Reply {
    issue_ticket(&app, &headers, sub, body, "activate").await
}

async fn reset_ticket(
    State(app): State<App>,
    headers: HeaderMap,
    Path(sub): Path<Uuid>,
    Json(body): Json<TicketRequest>,
) -> Reply {
    issue_ticket(&app, &headers, sub, body, "reset").await
}

async fn issue_ticket(
    app: &App,
    headers: &HeaderMap,
    sub: Uuid,
    body: TicketRequest,
    purpose: &'static str,
) -> Reply {
    let operation = if purpose == "activate" {
        "account.activation.issue"
    } else {
        "account.password_reset.issue"
    };
    let mut command = Command::start(
        app,
        headers,
        "account.admin",
        operation,
        &json!([sub, body]),
    )
    .await?;
    if let Some(response) = command.replay().await? {
        return Ok(response);
    }
    let reason = body.reason.as_deref().map(reason).transpose()?;
    if purpose == "reset" && reason.is_none() {
        return Err(Failure::api(400, "REASON_REQUIRED"));
    }
    let channel = body.delivery.as_deref().unwrap_or("manual");
    let delivery = match channel {
        "manual" => None,
        "external" => Some(
            app.delivery
                .as_ref()
                .ok_or_else(|| Failure::api(422, "DELIVERY_UNAVAILABLE"))?,
        ),
        _ => return Err(Failure::api(422, "INVALID_DELIVERY")),
    };
    let row = command.subject(sub).await?;
    version(row.version, body.expected_version)?;
    if row.status != "active" || row.activated_at.is_none() != (purpose == "activate") {
        return Err(conflict());
    }
    sqlx::query(
        "update activation_ticket set revoked_at=clock_timestamp()
        where account_id=$1 and purpose=$2 and consumed_at is null and revoked_at is null",
    )
    .bind(sub)
    .bind(purpose)
    .execute(&mut *command.tx)
    .await?;
    crate::delivery::discard_invalid(&mut command.tx, sub).await?;
    let expires_at = now(&mut command.tx).await?
        + if purpose == "activate" {
            Duration::hours(72)
        } else {
            Duration::minutes(30)
        };
    let ticket = random_token();
    let ticket_digest = sha256(&ticket);
    sqlx::query("insert into activation_ticket(token_digest,account_id,expires_at,purpose,delivery_channel,delivered_at)
        values ($1,$2,$3,$4,$5,case when $5='manual' then clock_timestamp() else null end)")
        .bind(&ticket_digest).bind(sub).bind(expires_at).bind(purpose).bind(channel).execute(&mut *command.tx).await?;
    sqlx::query("update account set version=version+1 where id=$1")
        .bind(sub)
        .execute(&mut *command.tx)
        .await?;
    let mut audit = Audit::new("ticket_issue", Some(command.actor), Some(sub));
    audit.reason = reason;
    audit.detail = json!({"purpose":purpose,"delivery":channel,"version":row.version+1});
    if let Some(delivery) = delivery {
        let reference = Uuid::now_v7();
        let payload = delivery.seal(reference, &ticket)?;
        sqlx::query(
            "insert into account_ticket_delivery(id,ticket_digest,sealed_payload) values($1,$2,$3)",
        )
        .bind(reference)
        .bind(ticket_digest)
        .bind(payload)
        .execute(&mut *command.tx)
        .await?;
        let id = reference.to_string();
        audit.target = Some(("ticket_delivery", &id));
        audit.insert(&mut command.tx).await?;
        return command
            .finish(
                Some(sub),
                202,
                json!({"delivery_ref":reference,"sub":sub,
            "expires_at":expires_at,"version":row.version+1}),
            )
            .await;
    }
    audit.insert(&mut command.tx).await?;
    let response =
        json!({"ticket":ticket,"sub":sub,"expires_at":expires_at,"version":row.version+1});
    let replay = json!({"code":"TICKET_ALREADY_ISSUED","sub":sub,"expires_at":expires_at,"version":row.version+1});
    command
        .finish_secret(Some(sub), 201, &response, 409, &replay)
        .await
}

pub async fn revoke_tickets(db: &mut PgConnection, sub: Uuid) -> Reply<()> {
    sqlx::query(
        "update activation_ticket set revoked_at=clock_timestamp()
        where account_id=$1 and consumed_at is null and revoked_at is null",
    )
    .bind(sub)
    .execute(&mut *db)
    .await?;
    crate::delivery::discard_invalid(db, sub).await?;
    Ok(())
}

#[derive(Deserialize)]
struct Complete {
    ticket: String,
    new_password: String,
}

async fn activate(State(app): State<App>, Json(body): Json<Complete>) -> Reply {
    complete(&app, body, "activate").await
}

async fn reset(State(app): State<App>, Json(body): Json<Complete>) -> Reply {
    complete(&app, body, "reset").await
}

pub async fn hash_with_budget(app: &App, password: String) -> Reply<String> {
    if !password_allowed(&password) || app.compromised.contains(&password) {
        return Err(Failure::api(422, "PASSWORD_POLICY"));
    }
    let held = app.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = held
            .hash_slots
            .try_acquire()
            .map_err(|_| Failure::unavailable())?;
        Ok(account_identity::hash_password(&password)?)
    })
    .await
    .map_err(|_| Failure::unavailable())?
}

pub async fn verify_with_budget(app: &App, password: String, hash: String) -> Reply<bool> {
    if password.len() > 512 {
        return Ok(false);
    }
    let held = app.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = held
            .hash_slots
            .try_acquire()
            .map_err(|_| Failure::unavailable())?;
        Ok(account_identity::verify_password(&password, &hash))
    })
    .await
    .map_err(|_| Failure::unavailable())?
}

async fn complete(app: &App, body: Complete, purpose: &str) -> Reply {
    let invalid = || Failure::api(400, "INVALID_TICKET");
    if !is_token(&body.ticket) {
        return Err(invalid());
    }
    let digest = sha256(&body.ticket);
    let sub: Uuid = sqlx::query_scalar("select account_id from activation_ticket
        where token_digest=$1 and purpose=$2 and consumed_at is null and revoked_at is null and expires_at>clock_timestamp()")
        .bind(&digest).bind(purpose).fetch_optional(&app.db).await?.ok_or_else(invalid)?;
    let hash = hash_with_budget(app, body.new_password).await?;
    let mut tx = app.db.begin().await?;
    let row = account(&mut tx, sub, true).await?.ok_or_else(invalid)?;
    if row.status != "active" || row.activated_at.is_none() != (purpose == "activate") {
        return Err(conflict());
    }
    let changed = sqlx::query("update activation_ticket set consumed_at=clock_timestamp()
        where token_digest=$1 and consumed_at is null and revoked_at is null and expires_at>clock_timestamp()")
        .bind(digest).execute(&mut *tx).await?.rows_affected();
    if changed == 0 {
        return Err(invalid());
    }
    if purpose == "activate" {
        let inserted = sqlx::query(
            "insert into password_credential(account_id,password_hash) values($1,$2)
            on conflict do nothing",
        )
        .bind(sub)
        .bind(hash)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(conflict());
        }
    } else {
        let updated = sqlx::query("update password_credential set password_hash=$2,changed_at=clock_timestamp() where account_id=$1")
            .bind(sub).bind(hash).execute(&mut *tx).await?.rows_affected();
        if updated == 0 {
            return Err(conflict());
        }
    }
    sqlx::query("update account set activated_at=coalesce(activated_at,clock_timestamp()),version=version+1 where id=$1")
        .bind(sub).execute(&mut *tx).await?;
    revoke_tickets(&mut tx, sub).await?;
    revoke_sessions(&mut tx, sub, None, None).await?;
    let mut audit = Audit::new("ticket_consume", Some(sub), Some(sub));
    audit.detail = json!({"purpose":purpose});
    audit.insert(&mut tx).await?;
    tx.commit().await?;
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct ChangePassword {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<ChangePassword>,
) -> Reply {
    crate::browser::same_origin(&app, &headers)?;
    let invalid = || Failure::api(401, "UNAUTHENTICATED");
    let cookie = crate::browser::cookie(&headers, crate::browser::SSO).ok_or_else(invalid)?;
    let mut db = app.db.acquire().await?;
    let session = account_storage::cookie_session(&mut db, &sha256(&cookie))
        .await?
        .ok_or_else(invalid)?;
    drop(db);
    let old: String =
        sqlx::query_scalar("select password_hash from password_credential where account_id=$1")
            .bind(session.account_id)
            .fetch_optional(&app.db)
            .await?
            .ok_or_else(invalid)?;
    crate::browser::charge_rate(&app, &headers, &session.account_id.to_string()).await?;
    if !verify_with_budget(&app, body.current_password, old.clone()).await? {
        return Err(invalid());
    }
    let new = hash_with_budget(&app, body.new_password).await?;
    let mut tx = app.db.begin().await?;
    account_storage::lock_session(&mut tx, session.id)
        .await?
        .ok_or_else(invalid)?;
    let updated = sqlx::query(
        "update password_credential set password_hash=$3,changed_at=clock_timestamp()
        where account_id=$1 and password_hash=$2",
    )
    .bind(session.account_id)
    .bind(old)
    .bind(new)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if updated == 0 {
        return Err(conflict());
    }
    sqlx::query("update account set version=version+1 where id=$1")
        .bind(session.account_id)
        .execute(&mut *tx)
        .await?;
    revoke_sessions(&mut tx, session.account_id, None, Some(session.id)).await?;
    revoke_tickets(&mut tx, session.account_id).await?;
    let mut audit = Audit::new(
        "session_revoke",
        Some(session.account_id),
        Some(session.account_id),
    );
    audit.detail = json!({"cause":"password_change"});
    audit.insert(&mut tx).await?;
    tx.commit().await?;
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}
