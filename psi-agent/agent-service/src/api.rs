use crate::{
    auth::{BrowserAuth, Principal, digest, fingerprint, mac, one, secret},
    business::{self, Answer, Evidence, Input, Tool},
    db, deletion,
    policy::{Policy, Review as ContentReview},
    pool, setting,
    transport::{Tls, https, json_body},
    vault::{Claim, Vault},
    worker::Review,
};
use async_stream::stream;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response, Sse, sse},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chrono::{DateTime, Utc};
use hmac::Mac;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    future::IntoFuture,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Semaphore, time::Instant};
use uuid::Uuid;

const LOCAL_STREAM_LIMIT: usize = 96;
const LOCAL_EVIDENCE_READ_LIMIT: usize = 12;

enum EvidenceVisibility {
    Full { cost: bool },
    InstructionLedger(Vec<business::Fact>),
}

#[derive(Clone, Debug)]
pub enum Error {
    Unauthorized,
    Proof,
    Nonce(String),
    Forbidden,
    Hidden,
    WarehouseScopeUnavailable,
    Invalid,
    InvalidCalendar,
    Conflict(&'static str),
    Gone(&'static str),
    Unsupported,
    Unavailable,
    ReplayUnavailable,
    Busy,
    SubjectBusy,
    Budget,
    SubjectModelBudget,
    Model,
    Blocked,
    PolicyUnavailable,
    SourceMissing,
    HistoryNotCovered,
    HistoryPending,
    LostLease,
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "AUTHORIZATION_REQUIRED",
            Self::Proof => "INVALID_DPOP_PROOF",
            Self::Nonce(_) => "USE_DPOP_NONCE",
            Self::Forbidden => "FORBIDDEN",
            Self::Hidden => "RESOURCE_NOT_VISIBLE",
            Self::WarehouseScopeUnavailable => "WAREHOUSE_SCOPE_UNAVAILABLE",
            Self::Invalid => "INVALID_ARGUMENT",
            Self::InvalidCalendar => "RUN_CALENDAR_INVALID",
            Self::Conflict(code) | Self::Gone(code) => code,
            Self::Unsupported => "VIEW_UNSUPPORTED",
            Self::Unavailable => "SOURCE_UNAVAILABLE",
            Self::ReplayUnavailable => "DPOP_REPLAY_UNAVAILABLE",
            Self::Busy => "RATE_LIMITED",
            Self::SubjectBusy => "SUBJECT_RUN_LIMIT",
            Self::Budget => "RUN_BUDGET",
            Self::SubjectModelBudget => "RUN_SUBJECT_MODEL_BUDGET",
            Self::Model => "MODEL_UNAVAILABLE",
            Self::Blocked => "CONTENT_BLOCKED",
            Self::PolicyUnavailable => "CONTENT_POLICY_UNAVAILABLE",
            Self::SourceMissing => "SOURCE_NOT_CONNECTED",
            Self::HistoryNotCovered => "HISTORY_NOT_COVERED",
            Self::HistoryPending => "HISTORY_PROJECTION_PENDING",
            Self::LostLease => "RUN_LEASE_LOST",
        }
    }

    pub fn run_code(&self) -> &'static str {
        self.code()
    }

    pub(crate) fn from_source_code(code: &str) -> Option<Self> {
        Some(match code {
            "AUTHORIZATION_REQUIRED" | "UNAUTHENTICATED" | "INVALID_TOKEN" => Self::Unauthorized,
            "FORBIDDEN" | "PERMISSION_DENIED" | "SCOPE_DENIED" => Self::Forbidden,
            "RESOURCE_NOT_VISIBLE" | "NOT_FOUND" => Self::Hidden,
            "WAREHOUSE_SCOPE_UNAVAILABLE" => Self::WarehouseScopeUnavailable,
            "SNAPSHOT_EXPIRED" | "REPORT_EXPIRED" => Self::Gone("SNAPSHOT_EXPIRED"),
            "CURSOR_EXPIRED" => Self::Gone("CURSOR_EXPIRED"),
            "SOURCE_NOT_CONNECTED" => Self::SourceMissing,
            "HISTORY_NOT_COVERED" => Self::HistoryNotCovered,
            "HISTORY_PROJECTION_PENDING" => Self::HistoryPending,
            _ => return None,
        })
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Unauthorized | Self::Proof | Self::Nonce(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Hidden | Self::WarehouseScopeUnavailable => StatusCode::NOT_FOUND,
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::InvalidCalendar => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Conflict(_) | Self::LostLease => StatusCode::CONFLICT,
            Self::Gone(_) => StatusCode::GONE,
            Self::Unsupported | Self::Blocked | Self::HistoryNotCovered => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::Busy | Self::SubjectBusy => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        let code = match self {
            Self::Unauthorized => "UNAUTHENTICATED",
            Self::Forbidden => "PERMISSION_DENIED",
            _ => self.code(),
        };
        let mut response = (status, Json(json!({"code":code}))).into_response();
        let header = response.headers_mut();
        header.insert(
            "cache-control",
            HeaderValue::from_static("private, no-store"),
        );
        match self {
            Self::Nonce(value) => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="use_dpop_nonce""#),
                );
                if let Ok(value) = value.parse() {
                    header.insert("dpop-nonce", value);
                }
            }
            Self::Proof => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="invalid_dpop_proof""#),
                );
            }
            Self::Unauthorized => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="invalid_token""#),
                );
            }
            Self::Busy | Self::SubjectBusy => {
                header.insert("retry-after", HeaderValue::from_static("10"));
            }
            _ => {}
        }
        response
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        tracing::warn!(
            sqlstate = error.as_database_error().and_then(|e| e.code()).as_deref(),
            pool_timeout = matches!(error, sqlx::Error::PoolTimedOut),
            "agent database request failed"
        );
        Self::Unavailable
    }
}

#[derive(Clone)]
struct App {
    db: PgPool,
    maintenance_db: PgPool,
    vault: Vault,
    auth: BrowserAuth,
    policy: Policy,
    http: Client,
    worker: Url,
    cursor_key: Arc<Vec<u8>>,
    streams: Arc<Semaphore>,
    evidence_reads: Arc<Semaphore>,
    context_cache: crate::context_cache::ContextCache,
    proxy_digest: Option<Vec<u8>>,
}

struct User(Principal);

impl FromRequestParts<App> for User {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Error> {
        let user = app
            .auth
            .authenticate(&app.db, &parts.headers, &parts.method, &parts.uri)
            .await?;
        app.organization(&user).await?;
        Ok(User(user))
    }
}

pub async fn serve() -> anyhow::Result<()> {
    let tls = Tls::load()?;
    let db = pool("AGENT_DATABASE_URL", 16).await?;
    let restored = deletion::check_startup(&db).await?;
    let bind: std::net::SocketAddr = setting("AGENT_HTTP_BIND")?.parse()?;
    let proxy_digest = std::env::var_os("AGENT_EDGE_TOKEN")
        .map(|_| secret("AGENT_EDGE_TOKEN").map(digest))
        .transpose()?;
    anyhow::ensure!(
        bind.ip().is_loopback() || proxy_digest.is_some(),
        "non-loopback bind requires AGENT_EDGE_TOKEN"
    );
    let app = App {
        db,
        maintenance_db: pool("AGENT_DATABASE_URL", 1).await?,
        vault: Vault::load().await?,
        auth: BrowserAuth::load(crate::auth::Accounts::new(tls.account()?)?, restored)?,
        policy: Policy::new()?,
        http: tls.http()?,
        worker: https(&setting("AGENT_WORKER_EVIDENCE_URL")?)?,
        cursor_key: Arc::new(secret("AGENT_CURSOR_KEY")?),
        streams: Arc::new(Semaphore::new(LOCAL_STREAM_LIMIT)),
        evidence_reads: Arc::new(Semaphore::new(LOCAL_EVIDENCE_READ_LIMIT)),
        context_cache: crate::context_cache::ContextCache::load(restored)?,
        proxy_digest,
    };
    let edge = Router::new()
        .route("/api/v1/conversations", get(directory).post(create))
        .route("/api/v1/conversations/{id}", axum::routing::delete(delete))
        .route(
            "/api/v1/conversations/{id}/messages",
            get(messages).post(admit),
        )
        .route("/api/v1/runs/{id}", get(run))
        .route("/api/v1/runs/{id}/events", get(events))
        .route("/api/v1/runs/{id}/cancel", post(cancel))
        .route("/api/v1/runs/{id}/evidence/{evidence_id}", get(evidence))
        .route("/api/v1/me/memories", get(memories))
        .route(
            "/api/v1/me/memories/{key}",
            axum::routing::put(put_memory).delete(delete_memory),
        )
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), edge_request))
        .layer(middleware::from_fn(error_envelope))
        .route("/readyz", get(ready))
        .with_state(app.clone());
    let internal = Router::new()
        .route("/internal/vault", post(take_key))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(app.clone());
    let internal_listener = tls.bind(&setting("AGENT_INTERNAL_BIND")?).await?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let pools = [
        ("api", &app.db),
        ("maintenance", &app.maintenance_db),
        ("vault", &app.vault.db),
    ];
    use crate::lifecycle::{DRAIN_LIMIT, termination, unexpected};
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let edge = axum::serve(listener, edge).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut edge = std::pin::pin!(edge.into_future());
    let mut internal = std::pin::pin!(internal_listener.serve("agent-worker", internal));
    tokio::select! {
        result = &mut edge => unexpected("API listener", result.map_err(Into::into)),
        result = &mut internal => unexpected("vault listener", result),
        _ = app.maintain() => unexpected("maintenance", Ok(())),
        _ = crate::capacity::observe(&pools, Some((&app.streams, LOCAL_STREAM_LIMIT))) => unexpected("API capacity sampling", Ok(())),
        result = crate::queue::publish_signals(), if crate::queue::publishes_signals() => unexpected("queue publisher", result),
        signal = termination() => {
            signal?;
            let _ = stop.send(());
            tracing::info!(active_streams = LOCAL_STREAM_LIMIT - app.streams.available_permits(), "agent API draining");
            tokio::select! {
                result = tokio::time::timeout(DRAIN_LIMIT, &mut edge) => match result {
                    Ok(result) => Ok(result?),
                    Err(_) => {
                        tracing::warn!(active_streams = LOCAL_STREAM_LIMIT - app.streams.available_permits(), "agent API drain deadline reached");
                        Ok(())
                    }
                },
                result = &mut internal => unexpected("vault listener", result),
            }
        },
    }
}

async fn error_envelope(request: Request<axum::body::Body>, next: Next) -> Response {
    let request_id = Uuid::now_v7().to_string();
    let mut response = next.run(request).await;
    let status = response.status();
    if status.is_client_error() || status.is_server_error() {
        let (mut parts, response_body) = response.into_parts();
        let mut body = axum::body::to_bytes(response_body, 64 * 1024)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let (code, message) = match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
                ("INVALID_ARGUMENT", "请检查请求参数。")
            }
            StatusCode::UNAUTHORIZED => ("UNAUTHENTICATED", "请重新授权。"),
            StatusCode::FORBIDDEN => ("PERMISSION_DENIED", "当前权限无法办理此操作。"),
            StatusCode::NOT_FOUND => ("RESOURCE_NOT_VISIBLE", "记录不可见或不存在。"),
            StatusCode::METHOD_NOT_ALLOWED => ("METHOD_NOT_ALLOWED", "此接口不支持该请求方法。"),
            StatusCode::CONFLICT => ("STATE_CONFLICT", "请核对当前状态后再办理。"),
            StatusCode::GONE => ("CURSOR_EXPIRED", "查询已过期，请重新读取。"),
            StatusCode::PAYLOAD_TOO_LARGE => ("PAYLOAD_TOO_LARGE", "请求内容超出限制。"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE => ("UNSUPPORTED_MEDIA_TYPE", "请求格式不受支持。"),
            StatusCode::TOO_MANY_REQUESTS => ("RATE_LIMITED", "请求过于频繁，请稍后重试。"),
            StatusCode::SERVICE_UNAVAILABLE => {
                ("SERVICE_UNAVAILABLE", "服务暂不可用，请稍后重试。")
            }
            _ => ("REQUEST_FAILED", "暂时无法完成请求。"),
        };
        if !body["code"].is_string() {
            body["code"] = json!(code);
        }
        body["message"] = json!(message);
        body["request_id"] = json!(request_id);
        body["retryable"] = json!(matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ));
        if let Some(seconds) = parts
            .headers
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            body["retry_after_ms"] = json!(seconds.saturating_mul(1000));
        }
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        response = Response::from_parts(parts, Json(body).into_response().into_body());
    }
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&request_id).expect("UUID header"),
    );
    tracing::info!(%request_id, %status, "request completed");
    response
}

async fn edge_request(
    State(app): State<App>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    if app.proxy_digest.as_ref().is_some_and(|expected| {
        one(request.headers(), "x-psi-agent-edge")
            .and_then(|v| B64.decode(v).ok())
            .map(digest)
            .as_ref()
            != Some(expected)
    }) {
        return Error::Hidden.into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn ready(State(app): State<App>) -> (StatusCode, Json<Value>) {
    if app.policy.revision().is_err() {
        return crate::transport::readiness(false);
    }
    let check = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::try_join!(
            sqlx::query("select 1 from agent_tenant limit 1").execute(&app.db),
            sqlx::query("select 1 from agent_vault limit 1").execute(&app.vault.db),
        )
    });
    crate::transport::readiness(check.await.is_ok_and(|result| result.is_ok()))
}

async fn take_key(State(app): State<App>, Json(claim): Json<Claim>) -> Result<Response, Error> {
    let (binding, mut credential) = app.vault.read(&app.db, &claim).await?;
    let data = app
        .auth
        .accounts
        .inspect(&credential.token, "agent-api", "")
        .await?;
    let user = Principal::from_ticket(data, &credential.token)?;
    if user.grant != credential.grant
        || user.org != credential.org
        || user.subject != credential.subject
    {
        return Err(Error::Unauthorized);
    }
    app.organization(&user).await?;
    binding.confirm(&app.db, &claim).await?;
    if credential.expiry <= Utc::now().timestamp() {
        return Err(Error::Unauthorized);
    }
    credential.client = Some(user.client);
    Ok(([("cache-control", "private, no-store")], Json(credential)).into_response())
}

impl App {
    async fn maintain(&self) {
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let business = db::maintenance(&self.maintenance_db).await;
            let vault = self.vault.maintain().await;
            if business.is_err() || vault.is_err() {
                tracing::warn!("agent maintenance will retry");
            }
            if let Ok(markers) = deletion::pending(&self.maintenance_db).await {
                for marker in markers {
                    if deletion::archive(&self.maintenance_db, &self.vault.db, &marker)
                        .await
                        .is_err()
                    {
                        tracing::warn!("agent deletion archive will retry");
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }
        }
    }

    fn cursor(&self, user: &Principal, purpose: &str, state: Value) -> String {
        let encoded = B64.encode(
            serde_json::to_vec(&json!({
                "iss":user.issuer,"sub":user.subject,"org":user.org,"purpose":purpose,
                "exp": Utc::now().timestamp()+900, "state":state
            }))
            .expect("serializable cursor"),
        );
        let signature = B64.encode(
            mac(&self.cursor_key, encoded.as_bytes())
                .finalize()
                .into_bytes(),
        );
        format!("{encoded}.{signature}")
    }

    fn decode_cursor(&self, user: &Principal, purpose: &str, value: &str) -> Result<Value, Error> {
        if value.len() > 8192 {
            return Err(Error::Invalid);
        }
        let (payload, tag) = value.split_once('.').ok_or(Error::Invalid)?;
        let tag = B64.decode(tag).map_err(|_| Error::Invalid)?;
        mac(&self.cursor_key, payload.as_bytes())
            .verify_slice(&tag)
            .map_err(|_| Error::Invalid)?;
        let data: Value = serde_json::from_slice(&B64.decode(payload).map_err(|_| Error::Invalid)?)
            .map_err(|_| Error::Invalid)?;
        if data["iss"] != user.issuer
            || data["sub"] != json!(user.subject)
            || data["org"] != json!(user.org)
            || data["purpose"] != purpose
        {
            return Err(Error::Invalid);
        }
        if data["exp"]
            .as_i64()
            .filter(|v| *v > Utc::now().timestamp())
            .is_none()
        {
            return Err(Error::Gone("CURSOR_EXPIRED"));
        }
        Ok(data["state"].clone())
    }

    async fn organization(&self, user: &Principal) -> Result<(), Error> {
        let mut unavailable = false;
        for tool in [Tool::PsiSelfOrganization, Tool::FinanceSelfOrganization] {
            if !user.scopes.iter().any(|scope| scope == tool.scope()) {
                continue;
            }
            match self
                .review(user, Uuid::new_v4(), Uuid::nil(), tool, json!({}))
                .await
            {
                Ok(data) if data["source"] == tool.source() => {
                    let membership = data.get("data").unwrap_or(&data);
                    if membership["active"] == true && membership["org_id"] == json!(user.org) {
                        return Ok(());
                    }
                    unavailable = true;
                }
                Err(Error::Hidden | Error::Forbidden | Error::SourceMissing) => {}
                Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                _ => unavailable = true,
            }
        }
        if unavailable {
            Err(Error::Unavailable)
        } else {
            Err(Error::Forbidden)
        }
    }

    async fn recheck(&self, user: &Principal) -> Result<(), Error> {
        let current = self
            .auth
            .accounts
            .inspect(&user.token, "agent-api", "")
            .await?;
        let current = Principal::from_ticket(current, &user.token)?;
        if current.org != user.org
            || current.subject != user.subject
            || current.grant != user.grant
            || current.scopes != user.scopes
        {
            return Err(Error::Forbidden);
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    limit: Option<i64>,
    cursor: Option<String>,
}

impl Page {
    fn limit(&self) -> Result<i64, Error> {
        let limit = self.limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid);
        }
        Ok(limit)
    }
}

async fn create(State(app): State<App>, User(user): User) -> Result<impl IntoResponse, Error> {
    let mut tx = app.db.begin().await?;
    db::available(&mut tx, &user, "create", 12).await?;
    let id = Uuid::now_v7();
    sqlx::query("insert into agent_tenant(org_id) values($1) on conflict do nothing")
        .bind(user.org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("insert into agent_conversation(id,issuer,subject,org_id) values($1,$2,$3,$4)")
        .bind(id)
        .bind(&user.issuer)
        .bind(user.subject)
        .bind(user.org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"conversation_id":id}))))
}

#[derive(sqlx::FromRow, Serialize)]
struct Conversation {
    conversation_id: Uuid,
    created_at: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    active_run_id: Option<Uuid>,
    #[serde(skip)]
    first_run_id: Option<Uuid>,
    #[serde(skip)]
    first_question: Option<String>,
    #[serde(skip)]
    first_context: Option<Value>,
    #[sqlx(skip)]
    title: String,
}

const DEFAULT_CONVERSATION_TITLE: &str = "经营查询";

impl Conversation {
    fn visible_title(&self, content: &ContentReview) -> Option<String> {
        let content = content.for_run(self.first_run_id?);
        let question = self.first_question.as_deref()?;
        check_message_input(&content, question, &self.first_context).ok()?;
        let title = conversation_title(question)?;
        content.check(&title).ok()?;
        Some(title)
    }
}

fn conversation_title(question: &str) -> Option<String> {
    const LIMIT: usize = 36;
    let question = question.trim();
    let question = [
        "能不能帮我",
        "可以帮我",
        "麻烦帮我",
        "能帮我",
        "请帮我",
        "请问",
        "帮我",
    ]
    .iter()
    .find_map(|prefix| question.strip_prefix(*prefix))
    .unwrap_or(question)
    .trim_start_matches(|c: char| c.is_whitespace() || "，、,:：".contains(c));
    let sentence = question
        .split(['。', '？', '?', '！', '!', '\n', '\r'])
        .find(|part| !part.trim().is_empty())?;
    let summary = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
    if summary.chars().count() <= LIMIT {
        return Some(summary);
    }
    let short: String = summary.chars().take(LIMIT - 1).collect();
    Some(format!("{}…", short.trim_end()))
}

#[cfg(test)]
mod conversation_title_tests {
    use super::conversation_title;

    #[test]
    fn uses_a_short_first_question_without_its_greeting_or_follow_up() {
        assert_eq!(
            conversation_title("请问，今天实物库存是多少？也请核对货值"),
            Some("今天实物库存是多少".into())
        );
        assert_eq!(
            conversation_title("  核对  上月库存\n和上上月对比"),
            Some("核对 上月库存".into())
        );
        assert_eq!(conversation_title("请问？"), None);
        assert_eq!(
            conversation_title(&"存".repeat(37)),
            Some(format!("{}…", "存".repeat(35)))
        );
    }
}

async fn directory(
    State(app): State<App>,
    User(user): User,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Error> {
    let take = page.limit()?;
    let (at, prev_at, prev_id) = if let Some(cursor) = page.cursor {
        let state = app.decode_cursor(&user, "directory", &cursor)?;
        (
            business::timestamp(&state["read_at"]).ok_or(Error::Invalid)?,
            business::timestamp(&state["last_activity_at"]),
            serde_json::from_value::<Uuid>(state["id"].clone()).ok(),
        )
    } else {
        (
            sqlx::query_scalar("select clock_timestamp()")
                .fetch_one(&app.db)
                .await?,
            None,
            None,
        )
    };
    let mut items = sqlx::query_as::<_, Conversation>(
        "select c.id as conversation_id,c.created_at,
         case when c.last_activity_at<=$4 then c.last_activity_at else coalesce(a.received_at,c.created_at) end as last_activity_at,
         r.id as active_run_id,first_prompt.id as first_run_id,
         case when jsonb_typeof(first_prompt.input->'text')='string' then first_prompt.input->>'text' end as first_question,
         first_prompt.input->'context' as first_context from agent_conversation c
         left join lateral (select received_at from agent_run where conversation_id=c.id and received_at<=$4 order by turn_seq desc limit 1) a on true
         left join lateral (select id from agent_run where conversation_id=c.id and status in ('queued','running') order by turn_seq limit 1) r on true
         left join lateral (select id,input from agent_run where conversation_id=c.id and received_at<=$4 order by turn_seq limit 1) first_prompt on true
         where c.org_id=$1 and c.issuer=$2 and c.subject=$3 and c.deleted_at is null and c.created_at<=$4
         and ($5::timestamptz is null or (case when c.last_activity_at<=$4 then c.last_activity_at else coalesce(a.received_at,c.created_at) end,c.id)<($5,$6))
         order by last_activity_at desc,c.id desc limit $7")
        .bind(user.org).bind(&user.issuer).bind(user.subject).bind(at).bind(prev_at).bind(prev_id).bind(take+1)
        .fetch_all(&app.db).await?;
    let has_next = items.len() as i64 > take;
    items.truncate(take as usize);
    let content = app.policy.review(user.org, None, "directory_titles").ok();
    for item in &mut items {
        item.title = content
            .as_ref()
            .and_then(|review| item.visible_title(review))
            .unwrap_or_else(|| DEFAULT_CONVERSATION_TITLE.into());
    }
    if content
        .as_ref()
        .is_some_and(|review| app.policy.ensure_current(review).is_err())
    {
        for item in &mut items {
            item.title = DEFAULT_CONVERSATION_TITLE.into();
        }
    }
    let next = items.last().filter(|_| has_next).map(|last| {
        app.cursor(
            &user,
            "directory",
            json!({
                "read_at":at,"last_activity_at":last.last_activity_at,"id":last.conversation_id
            }),
        )
    });
    Ok(Json(json!({"items":items,"next_cursor":next,"read_at":at})))
}

async fn admit(
    State(app): State<App>,
    User(user): User,
    Path(conversation): Path<Uuid>,
    headers: HeaderMap,
    Json(mut input): Json<Input>,
) -> Result<impl IntoResponse, Error> {
    let key = one(&headers, "idempotency-key")
        .filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(Error::Invalid)?;
    input.text = input.text.trim().to_owned();
    let new_question = business::new_task_question(&input.text);
    let starts_task = input.start_new_task || new_question.is_some();
    if input.text.is_empty()
        || input.text.chars().count() > 2000
        || input.context.warehouse_ids.len() > 200
        || input.context.sku_ids.len() > 200
        || (input.context.clear_warehouse_filter && !input.context.warehouse_ids.is_empty())
        || (input.context.clear_sku_filter && !input.context.sku_ids.is_empty())
        || (input.reply_to_run_id.is_some() && input.resume_from_run_id.is_some())
        || (starts_task
            && (input.reply_to_run_id.is_some()
                || input.resume_from_run_id.is_some()
                || crate::recall::target(new_question.unwrap_or(&input.text)).is_some()
                || crate::recall::choice_turn(new_question.unwrap_or(&input.text)).is_some()))
    {
        return Err(Error::Invalid);
    }
    let mut conn = app.db.acquire().await?;
    db::check_owner(&mut conn, &user, conversation, false).await?;
    let hash = digest(serde_json::to_vec(&input).map_err(|_| Error::Invalid)?);
    if let Some(prior) = db::replay(&mut conn, conversation, key, &hash).await? {
        return Ok((StatusCode::ACCEPTED, Json(prior)));
    }
    input.start_new_task = starts_task;
    let content = app.policy.review(user.org, None, "admission")?;
    content.value(&input)?;
    let received_at: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(&mut *conn)
        .await?;
    drop(conn);
    let deadline = received_at + chrono::Duration::seconds(db::DEADLINE_SECS);
    let id = Uuid::now_v7();
    let credential_ref = Uuid::new_v4();
    let op = account_delegation_client::AdmissionOperation {
        purpose: "run".into(),
        run_id: id.to_string(),
        request_hash: B64.encode(&hash),
        read_id: String::new(),
        evidence_id: String::new(),
    };
    let credential = app
        .auth
        .admission(&user, &op, deadline.timestamp())
        .inspect_err(|error| {
            tracing::warn!(
                code = error.code(),
                "agent admission could not sign receipt"
            )
        })?;
    app.vault
        .store(credential_ref, id, &credential)
        .await
        .inspect_err(|error| {
            tracing::warn!(
                code = error.code(),
                "agent admission could not store credential"
            )
        })?;
    let current = app.policy.review(user.org, Some(id), "admission_commit");
    if let Err(error) = current.and_then(|policy| policy.value(&input)) {
        let _ = app.vault.remove(credential_ref).await;
        return Err(error);
    }
    let mut result = db::admit(
        &app.db,
        &user,
        db::Admission {
            id,
            credential_ref,
            conversation,
            key,
            hash: &hash,
            input,
            received_at,
            deadline,
        },
    )
    .await;
    if let Err(error) = &result {
        tracing::debug!(code = error.code(), "agent admission returned an error");
    }
    if matches!(&result, Err(Error::Unavailable)) {
        result = match db::confirm_admission(&app.db, &user, conversation, key, &hash).await {
            Ok(Some(accepted)) => {
                if accepted.run_id == id {
                    crate::queue::publish();
                }
                Ok(accepted)
            }
            Ok(None) => {
                let _ = app.vault.remove(credential_ref).await;
                Err(Error::Unavailable)
            }
            Err(error) => Err(error),
        };
    }
    if result.as_ref().is_ok_and(|accepted| accepted.run_id != id)
        || matches!(
            result,
            Err(Error::Hidden | Error::Busy | Error::SubjectBusy | Error::Conflict(_))
        )
    {
        let _ = app.vault.remove(credential_ref).await;
    }
    Ok((StatusCode::ACCEPTED, Json(result?)))
}

#[derive(Clone, sqlx::FromRow)]
struct RunRow {
    run_id: Uuid,
    conversation_id: Uuid,
    message_id: Uuid,
    turn_seq: i64,
    received_at: DateTime<Utc>,
    status: String,
    error_code: Option<String>,
    contract_version: i16,
    input_text: Option<String>,
    input_context: Option<Value>,
    failed_input: Option<Value>,
    start_new_task: bool,
    condition_sources: Option<sqlx::types::Json<business::conditions::ConditionSources>>,
    answer: Option<sqlx::types::Json<Answer>>,
}

const RUN_COLUMNS: &str = "r.id as run_id,r.conversation_id,r.message_id,r.turn_seq,r.received_at,r.status,r.error_code,
    r.contract_version,case when jsonb_typeof(r.input->'text')='string' then r.input->>'text' end as input_text,
    r.input->'context' as input_context, coalesce(r.input->'start_new_task'='true'::jsonb,false) as start_new_task,
    case when r.status='failed' then jsonb_build_object(
        'context', coalesce(r.input->'context','{}'::jsonb),
        'reply_to_run_id', r.input->'reply_to_run_id', 'resume_from_run_id', r.input->'resume_from_run_id'
    ) end as failed_input,
    case when r.contract_version=any($1) then r.answer end as answer,
    case when r.contract_version=any($1) and jsonb_typeof(r.plan->'condition_sources')='object'
        then r.plan->'condition_sources' end as condition_sources";

#[derive(Deserialize, Serialize)]
struct FailedInput {
    context: business::Filters,
    reply_to_run_id: Option<Uuid>,
    resume_from_run_id: Option<Uuid>,
}

impl RunRow {
    fn parsed_failed_input(&self) -> Option<FailedInput> {
        serde_json::from_value(self.failed_input.clone()?).ok()
    }

    fn condition_sources(
        &self,
        visible: Option<&Answer>,
    ) -> business::conditions::PublicConditions {
        visible
            .zip(self.condition_sources.as_ref())
            .map(|(answer, sources)| business::conditions::visible_sources(&sources.0, answer))
            .unwrap_or_default()
    }

    fn check_input(&self, content: &ContentReview) -> Result<(), Error> {
        check_message_input(
            content,
            self.input_text.as_deref().ok_or(Error::Hidden)?,
            &self.input_context,
        )
    }
}

fn check_message_input(
    content: &ContentReview,
    text: &str,
    context: &Option<Value>,
) -> Result<(), Error> {
    content.check(text)?;
    content.value(context)
}

async fn owned_run(app: &App, user: &Principal, id: Uuid) -> Result<RunRow, Error> {
    let sql = format!(
        "select {RUN_COLUMNS} from agent_run r join agent_conversation c on c.id=r.conversation_id
        where r.id=$2 and c.org_id=$3 and c.issuer=$4 and c.subject=$5 and c.deleted_at is null"
    );
    sqlx::query_as(&sql)
        .bind(db::SUPPORTED_CONTRACTS)
        .bind(id)
        .bind(user.org)
        .bind(&user.issuer)
        .bind(user.subject)
        .fetch_optional(&app.db)
        .await?
        .ok_or(Error::Hidden)
}

async fn descriptors(app: &App, run: Uuid) -> Result<Vec<Evidence>, Error> {
    let items: Vec<sqlx::types::Json<Evidence>> =
        sqlx::query_scalar("select descriptor from agent_evidence where run_id=$1 order by id")
            .bind(run)
            .fetch_all(&app.db)
            .await?;
    Ok(items.into_iter().map(|item| item.0).collect())
}

async fn run(
    State(app): State<App>,
    User(user): User,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let row = owned_run(&app, &user, id).await?;
    let (answer, failed_input, policy_version) =
        if row.answer.is_some() || row.failed_input.is_some() {
            let content = app.policy.review(user.org, Some(id), "run_detail")?;
            let answer = app.visible_answer(&user, &row, &content).await?;
            let failed_input = if row.failed_input.is_some() && row.input_text.is_some() {
                match row.check_input(&content) {
                    Ok(()) => row.parsed_failed_input(),
                    Err(Error::Blocked) => None,
                    Err(error) => return Err(error),
                }
            } else {
                None
            };
            app.policy.ensure_current(&content)?;
            (answer, failed_input, Some(content.version()))
        } else {
            (app.unavailable_answer(&row), None, None)
        };
    Ok(Json(
        json!({"run_id":id,"conversation_id":row.conversation_id,"status":row.status,
        "received_at":row.received_at,"error_code":row.error_code,"answer":answer,"policy_version":policy_version,
        "start_new_task":row.start_new_task,"failed_input":failed_input,"condition_sources":row.condition_sources(answer.as_ref())}),
    ))
}

async fn messages(
    State(app): State<App>,
    User(user): User,
    Path(id): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Error> {
    let limit = page.limit()?;
    let purpose = format!("messages:{id}");
    let before = page
        .cursor
        .as_ref()
        .map(|cursor| app.decode_cursor(&user, &purpose, cursor))
        .transpose()?
        .as_ref()
        .and_then(Value::as_i64)
        .unwrap_or(i64::MAX);
    let mut conn = app.db.acquire().await?;
    db::check_owner(&mut conn, &user, id, false).await?;
    let sql = format!(
        "select {RUN_COLUMNS} from agent_run r where conversation_id=$2 and turn_seq<$3 order by turn_seq desc limit $4"
    );
    let rows = sqlx::query_as::<_, RunRow>(&sql)
        .bind(db::SUPPORTED_CONTRACTS)
        .bind(id)
        .bind(before)
        .bind(limit + 1)
        .fetch_all(&mut *conn)
        .await?;
    let active_run_id: Option<Uuid> = sqlx::query_scalar(
        "select id from agent_run where conversation_id=$1
        and status in ('queued','running') order by turn_seq limit 1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    drop(conn);
    let content = app.policy.review(user.org, None, "history")?;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let content = content.for_run(row.run_id);
        let (text, failed_input) = match row.input_text.as_deref() {
            Some(text) => match row.check_input(&content) {
                Ok(()) => (text, row.parsed_failed_input()),
                Err(Error::Blocked) => ("此消息不可显示。", None),
                Err(error) => return Err(error),
            },
            None => ("原消息暂不可显示。", None),
        };
        let answer = app.visible_answer(&user, row, &content).await?;
        items.push(json!({"message_id":row.message_id,"run_id":row.run_id,"turn_seq":row.turn_seq,"received_at":row.received_at,
            "text":text,"status":row.status,"error_code":row.error_code,"answer":answer,"policy_version":content.version(),
            "start_new_task":row.start_new_task,"failed_input":failed_input,"condition_sources":row.condition_sources(answer.as_ref())}));
    }
    let next = if rows.len() as i64 > limit {
        rows.get(limit as usize - 1)
            .map(|row| app.cursor(&user, &purpose, json!(row.turn_seq)))
    } else {
        None
    };
    let mut conn = app.db.acquire().await?;
    db::check_owner(&mut conn, &user, id, false).await?;
    app.policy.ensure_current(&content)?;
    Ok(Json(
        json!({"items":items,"next_cursor":next,"active_run_id":active_run_id,"read_at":Utc::now()}),
    ))
}

impl App {
    fn unavailable_answer(&self, row: &RunRow) -> Option<Answer> {
        (matches!(row.status.as_str(), "completed" | "clarification")
            && !db::SUPPORTED_CONTRACTS.contains(&row.contract_version))
        .then(|| Answer::clarification("该查询结果需要兼容版本才能查看。".into()))
    }

    async fn visible_answer(
        &self,
        user: &Principal,
        row: &RunRow,
        content: &ContentReview,
    ) -> Result<Option<Answer>, Error> {
        let Some(answer) = &row.answer else {
            return Ok(self.unavailable_answer(row));
        };
        if row.input_text.is_none() {
            return Ok(None);
        }
        let result = async {
            row.check_input(content)?;
            if let Some(business::BusinessAction::PurchasePayment { order_id }) = answer.action {
                let matches_input = row
                    .input_text
                    .as_deref()
                    .is_some_and(business::is_purchase_payment_request)
                    && row.input_context.as_ref().is_some_and(|context| {
                        context["reference"]["kind"] == "purchase_order"
                            && context["reference"]["id"] == json!(order_id)
                    });
                if row.status != "completed"
                    || row.contract_version < db::PURCHASE_PAYMENT_ENTRY_CONTRACT
                    || order_id.is_nil()
                    || !matches_input
                {
                    return Err(Error::Blocked);
                }
                let action = Answer::purchase_payment(Some(order_id));
                content.value(&action)?;
                return Ok(action);
            }
            self.project_answer(user, row, &answer.0, content).await
        }
        .await;
        match result {
            Ok(answer) => Ok(Some(answer)),
            Err(Error::Blocked) => Ok(Some(Answer::clarification("此回答不可显示。".into()))),
            Err(error) => Err(error),
        }
    }

    async fn project_answer(
        &self,
        user: &Principal,
        row: &RunRow,
        answer: &Answer,
        content: &ContentReview,
    ) -> Result<Answer, Error> {
        let run = row.run_id;
        if answer.evidence.is_empty() {
            if answer.coverage != "clarification" || !answer.facts.is_empty() {
                let missing = if answer.facts.is_empty() {
                    answer.missing.clone()
                } else {
                    vec!["原答案缺少可核验的证据。".into()]
                };
                return content.completed(vec![], &mut Vec::new(), missing);
            }
            let mut answer = content.clarification(answer.clone())?;
            if !answer.history_choices.is_empty() {
                return self
                    .project_history_choices(user, row, answer, content)
                    .await;
            }
            if answer.candidates.is_empty() {
                return Ok(answer);
            }
            let descriptor = descriptors(self, run)
                .await?
                .into_iter()
                .find(|item| item.call.tool.is_catalogue_lookup());
            if let Some(descriptor) = descriptor {
                let tool = descriptor.call.tool;
                let current = async {
                    content.value(&descriptor.call.args)?;
                    let result = self
                        .review(user, run, descriptor.id, tool, descriptor.call.args.clone())
                        .await?;
                    content.masked_value(&result)?;
                    business::catalogue_candidates(&descriptor.call, &result)
                }
                .await;
                match current {
                    Ok(allowed) => {
                        answer
                            .candidates
                            .retain(|prior| allowed.iter().any(|now| prior.matches_current(now)));
                        if answer.candidates.is_empty() {
                            answer.text = if tool == Tool::PurchaseOrderCandidates {
                                "原采购单候选已变更，请重新查询。"
                            } else {
                                "原查询候选已变更，请重新查询。"
                            }
                            .into();
                        }
                    }
                    Err(
                        error @ (Error::Unauthorized | Error::Blocked | Error::PolicyUnavailable),
                    ) => {
                        return Err(error);
                    }
                    Err(error) => {
                        answer.candidates.clear();
                        answer.text = if tool == Tool::PurchaseOrderCandidates
                            && matches!(&error, Error::Forbidden | Error::Hidden)
                        {
                            "当前权限下无法列出采购单候选。"
                        } else {
                            "当前无法复核原查询候选。"
                        }
                        .into();
                        answer.missing.push(business::source_gap(tool, &error));
                    }
                }
            } else {
                answer.candidates.clear();
                answer.text = "原查询候选缺少可复核的来源，请重新查询。".into();
            }
            self.recheck(user).await?;
            owned_run(self, user, run).await?;
            return content.clarification(answer);
        }
        content.masked_text(&answer.text)?;
        let explanation = answer.explanation.as_ref();
        let mut evidence = descriptors(self, run).await?;
        let answer =
            content.completed(answer.facts.clone(), &mut evidence, answer.missing.clone())?;
        let mut visible = Vec::new();
        let mut verified_full = BTreeSet::new();
        let mut facts = Vec::new();
        let mut missing = answer.missing.clone();
        let mut cursors = BTreeMap::new();
        for item in &evidence {
            match self
                .recheck_evidence(user, run, item, &evidence, content, &mut cursors)
                .await
            {
                Ok((_, EvidenceVisibility::Full { cost })) => {
                    if !cost
                        && answer
                            .facts
                            .iter()
                            .any(|fact| fact.evidence_id == item.id && fact.cost)
                    {
                        missing.push("成本金额在当前权限下不可见。".into());
                    }
                    facts.extend(
                        answer
                            .facts
                            .iter()
                            .filter(|fact| fact.evidence_id == item.id && (cost || !fact.cost))
                            .cloned(),
                    );
                    verified_full.insert(item.id);
                    visible.push(item.clone());
                }
                Ok((_, EvidenceVisibility::InstructionLedger(current))) => {
                    let before = facts.len();
                    facts.extend(
                        answer
                            .facts
                            .iter()
                            .filter(|fact| {
                                fact.evidence_id == item.id
                                    && business::is_instruction_ledger_fact(fact)
                                    && current.iter().any(|observed| {
                                        fact.label == observed.label
                                            && fact.value == observed.value
                                            && fact.unit == observed.unit
                                    })
                            })
                            .cloned(),
                    );
                    if facts.len() > before {
                        visible.push(item.clone());
                    }
                    missing.push(business::FINANCE_INSTRUCTION_CHANNEL_RESTRICTED.into());
                }
                Err(error @ (Error::Unauthorized | Error::Blocked)) => return Err(error),
                Err(error) => missing.push(business::source_gap(item.call.tool, &error)),
            }
        }
        self.recheck(user).await?;
        owned_run(self, user, run).await?;
        let before = facts.len();
        facts.retain(|fact| {
            fact.dependencies
                .iter()
                .all(|id| verified_full.contains(id))
        });
        if facts.len() != before {
            missing.push("原结论所需的部分来源目前无法核实。".into());
        }
        facts.sort_by_key(|fact| fact.dependencies.is_empty());
        let mut answer = content.completed(facts, &mut visible, missing)?;
        if let Some(explanation) = explanation
            && explanation.matches(&answer)
            && content.allows_explanation(&explanation.text)?
        {
            if row.contract_version < db::BUSINESS_EXPLANATION_CONTRACT {
                answer.text.clone_from(&explanation.text);
            } else if answer.text != explanation.text {
                let text = format!("{}\n\n{}", explanation.text, answer.text);
                if content.allows_explanation(&text)? {
                    answer.text = text;
                }
            }
        }
        Ok(answer)
    }

    async fn recheck_evidence(
        &self,
        user: &Principal,
        run: Uuid,
        item: &Evidence,
        entries: &[Evidence],
        content: &ContentReview,
        cursors: &mut BTreeMap<Uuid, String>,
    ) -> Result<(Value, EvidenceVisibility), Error> {
        let verify = async |page: &Evidence, tool, args: Value| {
            content.value(&args)?;
            let data = self.review(user, run, page.id, tool, args).await?;
            content.masked_value(&data)?;
            let visibility = match page.current_cost(&data, user.org) {
                Ok(cost) => EvidenceVisibility::Full { cost },
                Err(Error::Hidden) if page.call.tool == Tool::FinanceInstructionStatus => {
                    let payload = data.get("data").unwrap_or(&data);
                    if payload["channel"]["coverage"] != "partial"
                        || payload["channel"]["missing"] != "restricted"
                    {
                        return Err(Error::Hidden);
                    }
                    let (_, mut facts, _) =
                        business::check_result(&page.call, &data, None, user.org, None)?;
                    facts.retain(business::is_instruction_ledger_fact);
                    EvidenceVisibility::InstructionLedger(facts)
                }
                Err(error) => return Err(error),
            };
            Ok((data, visibility))
        };
        let call = item.review_call();
        let mut predecessors = Vec::new();
        if call.args["cursor"].is_string() && call.tool.has_finance_pages() {
            predecessors = entries
                .iter()
                .filter(|page| page.id < item.id && item.same_finance_query(page))
                .collect();
            predecessors.sort_unstable_by_key(|page| page.id);
        }
        let mut args = call.args;
        if let Some(cursor) = predecessors.last().and_then(|page| cursors.get(&page.id)) {
            args["cursor"] = json!(cursor);
        }
        let mut checked = verify(item, call.tool, args.clone()).await;
        if let Err(Error::Gone("CURSOR_EXPIRED")) = checked {
            if predecessors
                .first()
                .is_some_and(|page| page.call.args.get("cursor").is_none())
                && predecessors.len() < crate::tool_ledger::LIMIT as usize
            {
                // Refresh only via pages whose original result still verifies.
                let mut next = Value::Null;
                for page in predecessors {
                    if let Some(cursor) = cursors.get(&page.id) {
                        next = json!(cursor);
                        continue;
                    }
                    let mut args = page.call.args.clone();
                    if args.get("cursor").is_some() {
                        args["cursor"] = next;
                    }
                    let (data, _) = verify(page, page.call.tool, args).await?;
                    let cursor = finance_next_cursor(&data).ok_or(Error::Hidden)?;
                    next = json!(cursor);
                    cursors.insert(page.id, cursor.to_owned());
                }
                args["cursor"] = next;
                checked = verify(item, call.tool, args).await;
            }
        }
        let (data, cost) = checked?;
        if item.call.tool.has_finance_pages()
            && let Some(cursor) = finance_next_cursor(&data)
        {
            cursors.insert(item.id, cursor.to_owned());
        }
        Ok((data, cost))
    }

    async fn project_history_choices(
        &self,
        user: &Principal,
        row: &RunRow,
        mut answer: Answer,
        content: &ContentReview,
    ) -> Result<Answer, Error> {
        let superseded: bool = sqlx::query_scalar(
            "select exists(select from agent_run
             where conversation_id=$1 and turn_seq>$2 and status in ('completed','clarification'))",
        )
        .bind(row.conversation_id)
        .bind(row.turn_seq)
        .fetch_one(&self.db)
        .await?;
        let offered = std::mem::take(&mut answer.history_choices);
        if superseded {
            answer.text = "这次历史查询选择已结束。".into();
        } else {
            for choice in offered.into_iter().take(crate::recall::CHOICE_LIMIT) {
                if self
                    .history_choice_visible(user, row, &choice, content)
                    .await?
                {
                    answer.history_choices.push(choice);
                }
            }
            if answer.history_choices.is_empty() {
                answer.text = "原历史查询已不可选，请重新描述查询条件。".into();
            }
        }
        self.recheck(user).await?;
        owned_run(self, user, row.run_id).await?;
        content.clarification(answer)
    }

    async fn history_choice_visible(
        &self,
        user: &Principal,
        anchor: &RunRow,
        choice: &crate::recall::Choice,
        content: &ContentReview,
    ) -> Result<bool, Error> {
        let source = match owned_run(self, user, choice.run_id).await {
            Ok(source) => source,
            Err(Error::Hidden) => return Ok(false),
            Err(error) => return Err(error),
        };
        let content = content.for_run(choice.run_id);
        let ids = source
            .answer
            .as_ref()
            .and_then(|answer| crate::recall::inventory_evidence(&answer.0));
        let Some(ids) = ids.filter(|ids| {
            ids.len() <= 3
                && source.status == "completed"
                && source.conversation_id == anchor.conversation_id
                && source.turn_seq == choice.turn_seq
                && source.turn_seq < anchor.turn_seq
                && source.check_input(&content).is_ok()
                && source
                    .input_text
                    .as_ref()
                    .is_some_and(|text| crate::recall::question_excerpt(text) == choice.question)
        }) else {
            return Ok(false);
        };
        let mut entries = descriptors(self, source.run_id).await?;
        entries.retain(|item| ids.contains(&item.id));
        if entries.len() != ids.len()
            || std::iter::once(&choice.window)
                .chain(choice.comparison.as_ref())
                .any(|window| {
                    !entries
                        .iter()
                        .any(|item| item.window.as_ref() == Some(window))
                })
        {
            return Ok(false);
        }
        for item in entries {
            let call = item.review_call();
            if content.evidence_masked(&item)? || content.value(&call.args).is_err() {
                return Ok(false);
            }
            match self
                .review(user, source.run_id, item.id, call.tool, call.args)
                .await
                .and_then(|data| {
                    content.masked_value(&data)?;
                    item.current_cost(&data, user.org)
                }) {
                Ok(_) => {}
                Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                Err(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    async fn review(
        &self,
        user: &Principal,
        run: Uuid,
        evidence_id: Uuid,
        tool: Tool,
        args: Value,
    ) -> Result<Value, Error> {
        let _permit = self.evidence_reads.try_acquire().map_err(|_| Error::Busy)?;
        let read_id = Uuid::new_v4();
        let membership = tool.reads_organization();
        let op = account_delegation_client::AdmissionOperation {
            purpose: if membership {
                "organization_read"
            } else {
                "evidence_read"
            }
            .into(),
            run_id: run.to_string(),
            evidence_id: if membership {
                String::new()
            } else {
                evidence_id.to_string()
            },
            read_id: read_id.to_string(),
            request_hash: fingerprint(
                serde_json::to_vec(&(tool, &args)).map_err(|_| Error::Invalid)?,
            ),
        };
        let mut credential = self
            .auth
            .admission(user, &op, Utc::now().timestamp() + 15)?;
        if membership {
            credential.scopes = tool
                .delegated_scopes(&credential.scopes)
                .ok_or(Error::Forbidden)?;
        }
        let response = self
            .http
            .post(self.worker.clone())
            .json(&Review {
                credential,
                run,
                evidence_id,
                read_id,
                tool,
                args,
            })
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        let status = response.status();
        let data = json_body(response, 1_048_576)
            .await
            .map_err(|_| Error::Unavailable)?;
        if status == StatusCode::OK {
            return Ok(data);
        }
        if let Some(error) = data["code"].as_str().and_then(Error::from_source_code) {
            return Err(error);
        }
        match status.as_u16() {
            401 => Err(Error::Unauthorized),
            403 => Err(Error::Forbidden),
            404 => Err(Error::Hidden),
            410 => Err(Error::Gone("SNAPSHOT_EXPIRED")),
            429 => Err(Error::Busy),
            _ => Err(Error::Unavailable),
        }
    }
}

async fn cancel(
    State(app): State<App>,
    User(user): User,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let row = owned_run(&app, &user, id).await?;
    let mut tx = app.db.begin().await?;
    db::check_owner(&mut tx, &user, row.conversation_id, true).await?;
    let status = db::cancel(&mut tx, id).await?;
    tx.commit().await?;
    if status == "cancelled" {
        crate::queue::publish();
    }
    Ok(Json(json!({"run_id":id,"status":status})))
}

async fn delete(
    State(app): State<App>,
    User(user): User,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, Error> {
    let mut tx = app.db.begin().await?;
    let owner = db::check_owner(&mut tx, &user, id, true).await;
    if matches!(owner, Err(Error::Hidden)) {
        let prior = deletion::prior(&mut tx, &user, "conversation", &id.to_string(), None).await?;
        tx.commit().await?;
        let prior = prior.ok_or(Error::Hidden)?;
        if let Some(scope) = app
            .context_cache
            .scope(user.org, &user.issuer, user.subject, id)
        {
            scope.purge().await;
        }
        deletion::archive(&app.db, &app.vault.db, &prior).await?;
        return Ok(Json(json!({"deleted":true})));
    }
    owner?;
    sqlx::query("update agent_conversation set deleted_at=clock_timestamp() where id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let active: Vec<Uuid> = sqlx::query_scalar("select id from agent_run where conversation_id=$1 and status in ('queued','running') order by turn_seq")
        .bind(id).fetch_all(&mut *tx).await?;
    for run_id in active {
        db::cancel(&mut tx, run_id).await?;
    }
    let marker = deletion::append(&mut tx, &user, "conversation", &id.to_string(), None).await?;
    tx.commit().await?;
    crate::queue::publish();
    if let Some(scope) = app
        .context_cache
        .scope(user.org, &user.issuer, user.subject, id)
    {
        scope.purge().await;
    }
    deletion::archive(&app.db, &app.vault.db, &marker).await?;
    Ok(Json(json!({"deleted":true})))
}

#[derive(Deserialize)]
struct Event {
    seq: i64,
    kind: String,
    payload: Value,
}

#[derive(sqlx::FromRow)]
struct EventBatch {
    status: String,
    next_event_seq: i64,
    events: sqlx::types::Json<Vec<Event>>,
}

async fn stream_batch(
    db: &PgPool,
    user: &Principal,
    id: Uuid,
    last: i64,
) -> Result<Option<EventBatch>, Error> {
    Ok(sqlx::query_as(
        "select r.status,r.next_event_seq,coalesce(
           (select jsonb_agg(to_jsonb(batch) order by batch.seq)
            from (select seq,kind,payload from agent_event where run_id=r.id and seq>$2
                  order by seq limit 32) batch), '[]'::jsonb) as events
         from agent_run r join agent_conversation c on c.id=r.conversation_id
         where r.id=$1 and c.org_id=$3 and c.issuer=$4 and c.subject=$5 and c.deleted_at is null",
    )
    .bind(id)
    .bind(last)
    .bind(user.org)
    .bind(&user.issuer)
    .bind(user.subject)
    .fetch_optional(db)
    .await?)
}

async fn events(
    State(app): State<App>,
    User(user): User,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let mut last = if headers.contains_key("last-event-id") {
        one(&headers, "last-event-id")
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v >= 0)
            .ok_or(Error::Invalid)?
    } else {
        0
    };
    let (first_unread, next): (Option<i64>, i64) = sqlx::query_as(
        "select (select min(seq) from agent_event where run_id=r.id and seq>$2),r.next_event_seq
         from agent_run r join agent_conversation c on c.id=r.conversation_id
         where r.id=$1 and c.org_id=$3 and c.issuer=$4 and c.subject=$5 and c.deleted_at is null",
    )
    .bind(id)
    .bind(last)
    .bind(user.org)
    .bind(&user.issuer)
    .bind(user.subject)
    .fetch_optional(&app.db)
    .await?
    .ok_or(Error::Hidden)?;
    if last >= next {
        return Err(Error::Invalid);
    }
    if last + 1 < first_unread.unwrap_or(next) {
        return Err(Error::Gone("CURSOR_EXPIRED"));
    }
    db::available_read(&app.db, &user, "stream", 128).await?;
    let permit = app
        .streams
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    let lease = db::StreamLease::acquire(&app.db, &user).await?;
    let output = stream! {
        let _permit = permit;
        let _lease = lease;
        let stop = Utc::now().timestamp().saturating_add(30).min(user.exp);
        let idle_interval = Duration::from_millis(3500 + u64::from(Uuid::new_v4().as_bytes()[15]) * 5);
        let mut checked_at = Instant::now();
        loop {
            if Utc::now().timestamp() >= stop { break; }
            let Ok(Some(batch)) = stream_batch(&app.db, &user, id, last).await else { break; };
            let pending = batch.events.len();
            if pending == 0 && (!db::ACTIVE.contains(&batch.status.as_str()) || last + 1 < batch.next_event_seq) {
                break;
            }
            if pending != 0 || checked_at.elapsed() >= idle_interval {
                tracing::trace!(target: "psi_agent_service::capacity", with_events = pending != 0, "agent stream authorization check");
                if app.recheck(&user).await.is_err() { break; }
                checked_at = Instant::now();
            }
            for event in batch.events.0 {
                if Utc::now().timestamp() >= stop || event.seq != last+1 { return; }
                last = event.seq;
                yield Ok::<_,Infallible>(sse::Event::default().id(last.to_string()).event(event.kind).data(event.payload.to_string()));
            }
            if !db::ACTIVE.contains(&batch.status.as_str()) && pending < 32 { break; }
            tokio::time::sleep(Duration::from_millis(900)).await;
        }
    };
    let mut response = Sse::new(output)
        .keep_alive(sse::KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceQuery {
    view: String,
    limit: Option<i64>,
    cursor: Option<String>,
}

async fn evidence(
    State(app): State<App>,
    User(user): User,
    Path((run, id)): Path<(Uuid, Uuid)>,
    Query(query): Query<EvidenceQuery>,
) -> Result<Json<Value>, Error> {
    let row = owned_run(&app, &user, run).await?;
    let content = app.policy.review(user.org, Some(run), "evidence")?;
    row.check_input(&content)?;
    let raw = row.answer.ok_or(Error::Hidden)?;
    content.masked_text(&raw.text)?;
    let mut evidence = descriptors(&app, run).await?;
    let original = evidence
        .iter()
        .find(|item| item.id == id)
        .ok_or(Error::Hidden)?;
    let had_target = original.target.is_some();
    content.completed(raw.facts.clone(), &mut evidence, raw.missing.clone())?;
    let item = evidence
        .iter()
        .find(|item| item.id == id)
        .ok_or(Error::Blocked)?;
    db::available_read(&app.db, &user, "evidence", 140).await?;
    content.value(&item.review_call().args)?;
    let mut value = match query.view.as_str() {
        "record" if query.cursor.is_none() && query.limit.is_none() => {
            let target = item.target.as_ref().ok_or(if had_target {
                Error::Blocked
            } else {
                Error::Unsupported
            })?;
            let current = app
                .review(&user, run, id, item.call.tool, item.call.args.clone())
                .await?;
            content.masked_value(&current)?;
            let (observed, _, _) =
                business::check_result(&item.call, &current, None, user.org, None)?;
            if observed.target.as_ref().is_none_or(|value| {
                value.id != target.id || value.org_id != user.org || value.kind != target.kind
            }) {
                return Err(Error::Hidden);
            }
            json!({"source":item.call.tool.source(),"evidence_id":id,"read_at":observed.read_at,"target":target,"target_mode":"current"})
        }
        "detail" if item.snapshot.is_none() => {
            if query.cursor.is_some() || query.limit.is_some() {
                return Err(Error::Invalid);
            }
            let fields =
                business::finance_evidence_fields(item.call.tool).ok_or(Error::Unsupported)?;
            let (current, _) = app
                .recheck_evidence(&user, run, item, &evidence, &content, &mut BTreeMap::new())
                .await?;
            let payload = current.get("data").unwrap_or(&current);
            let projected = if item.call.args.get("aggregate").is_some() {
                let summary = &payload["summary"];
                let mut row = json!({"item_count":summary["item_count"],"direction":item.call.args["direction"]});
                if item.call.args["aggregate"]["operation"] != "count"
                    && !summary["value"].is_null()
                {
                    row["amount_minor"] = summary["value"].clone();
                }
                if item.call.args["aggregate"]["include_record"] == true {
                    for key in [
                        "item_id",
                        "doc_id",
                        "posting_id",
                        "partner_id",
                        "due_on",
                        "tied_count",
                    ] {
                        if let Some(value) = summary["record"].get(key) {
                            row[key] = value.clone();
                        }
                    }
                }
                vec![row]
            } else {
                let settlement = item.call.tool == Tool::FinanceSettlementEvidence;
                let simulated = settlement && payload["simulated"] == true;
                let rows = if settlement {
                    std::slice::from_ref(payload)
                } else {
                    payload["items"]
                        .as_array()
                        .ok_or(Error::Unavailable)?
                        .as_slice()
                };
                rows.iter()
                    .map(|row| {
                        Value::Object(
                            row.as_object()
                                .into_iter()
                                .flatten()
                                .filter(|(key, _)| {
                                    let open_item_identity = item.call.tool
                                        == Tool::FinanceOpenItems
                                        && matches!(
                                            key.as_str(),
                                            "partner_id" | "partner_name" | "doc_no"
                                        );
                                    (fields.contains(&key.as_str()) || open_item_identity)
                                        && (!simulated
                                            || !matches!(
                                                key.as_str(),
                                                "amount_minor" | "applied_minor"
                                            ))
                                })
                                .map(|(key, value)| (key.clone(), value.clone()))
                                .collect(),
                        )
                    })
                    .collect()
            };
            let (items, restricted) = content.evidence_rows(projected)?;
            json!({"source":item.call.tool.source(),"evidence_id":id,"read_at":item.read_at,
                "coverage":current["coverage"],"items":items,"next_cursor":null,"cutoff":item.cutoff,
                "restricted_fields": if restricted { vec!["content"] } else { vec![] }})
        }
        "detail" => {
            let snapshot = item.snapshot.ok_or(Error::Unsupported)?;
            let window = item.window.as_ref().ok_or(Error::Unavailable)?;
            let limit = Page {
                limit: query.limit,
                cursor: None,
            }
            .limit()?;
            let purpose = format!("evidence:{run}:{id}:{snapshot}");
            let mut args = item.snapshot_args(limit);
            if let Some(cursor) = query.cursor {
                let state = app.decode_cursor(&user, &purpose, &cursor)?;
                if state["limit"] != limit {
                    return Err(Error::Invalid);
                }
                args["cursor"] = state
                    .get("cursor")
                    .cloned()
                    .filter(Value::is_string)
                    .ok_or(Error::Invalid)?;
            }
            let data = app
                .review(&user, run, id, Tool::InventoryEvidencePage, args)
                .await?;
            item.current_cost(&data, user.org)?;
            let rows = data["items"].as_array().ok_or(Error::Unavailable)?;
            let (mut items, restricted) = content.evidence_rows(rows.clone())?;
            for row in &mut items {
                if row["doc_kind"] == "receipt"
                    && let Some(id) = row["doc_id"]
                        .as_str()
                        .and_then(|id| Uuid::parse_str(id).ok())
                {
                    row["target"] =
                        json!({"service":"psi-server","kind":"receipt","id":id,"org_id":user.org});
                }
            }
            let next = data["next_cursor"]
                .as_str()
                .map(|cursor| app.cursor(&user, &purpose, json!({"cursor":cursor,"limit":limit})));
            let mut fields = data["restricted_fields"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if restricted {
                fields.push(json!("content"));
            }
            json!({"source":item.call.tool.source(),"evidence_id":id,"snapshot_ref":id,"window":window,
                "read_at":item.read_at,"source_watermark":item.source_watermark,"warehouse_scope":item.warehouse_scope,"coverage":data["coverage"],"items":items,
                "next_cursor":next,"missing":data["missing"],"restricted_fields":fields})
        }
        _ => return Err(Error::Invalid),
    };
    content.value(&value)?;
    app.recheck(&user).await?;
    owned_run(&app, &user, run).await?;
    app.policy.ensure_current(&content)?;
    value["policy_version"] = json!(content.version());
    Ok(Json(value))
}

fn finance_next_cursor(data: &Value) -> Option<&str> {
    data.get("data").unwrap_or(data)["next_cursor"].as_str()
}

#[derive(Serialize, sqlx::FromRow)]
struct Memory {
    key: String,
    version: i64,
    value: Option<Value>,
    updated_at: DateTime<Utc>,
}

async fn memories(State(app): State<App>, User(user): User) -> Result<Json<Value>, Error> {
    let content = app.policy.review(user.org, None, "memory_read")?;
    let mut rows = sqlx::query_as::<_, Memory>(
        "select key,version,value,updated_at from agent_memory
        where org_id=$1 and issuer=$2 and subject=$3 and client_id=$4 order by key",
    )
    .bind(user.org)
    .bind(&user.issuer)
    .bind(user.subject)
    .bind(&user.client)
    .fetch_all(&app.db)
    .await?;
    for memory in &mut rows {
        if let Some(value) = &memory.value {
            match content.value(value) {
                Ok(()) => {}
                Err(Error::Blocked) => memory.value = None,
                Err(error) => return Err(error),
            }
        }
    }
    app.policy.ensure_current(&content)?;
    Ok(Json(json!({"items":rows})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryCommand {
    expected_version: i64,
    value: Option<Value>,
}

async fn put_memory(
    State(app): State<App>,
    User(user): User,
    Path(key): Path<String>,
    Json(command): Json<MemoryCommand>,
) -> Result<Json<Memory>, Error> {
    let value = command.value.ok_or(Error::Invalid)?;
    if key != "default_warehouse"
        || value
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_none()
    {
        return Err(Error::Invalid);
    }
    app.policy
        .review(user.org, None, "memory_write")?
        .value(&value)?;
    save_memory(app, user, key, command.expected_version, Some(value)).await
}

async fn delete_memory(
    State(app): State<App>,
    User(user): User,
    Path(key): Path<String>,
    Json(command): Json<MemoryCommand>,
) -> Result<Json<Memory>, Error> {
    if command.value.is_some() {
        return Err(Error::Invalid);
    }
    save_memory(app, user, key, command.expected_version, None).await
}

async fn save_memory(
    app: App,
    user: Principal,
    key: String,
    expected: i64,
    value: Option<Value>,
) -> Result<Json<Memory>, Error> {
    if key != "default_warehouse" || expected < 0 || (expected == 0 && value.is_none()) {
        return Err(Error::Invalid);
    }
    let mut tx = app.db.begin().await?;
    let common = if expected == 0 {
        "insert into agent_memory(org_id,issuer,subject,client_id,key,value,version)
        select $1,$2,$3,$4,$5,$6,1 where $7=0 on conflict do nothing returning key,version,value,updated_at"
    } else {
        "update agent_memory set value=$6,version=version+1,updated_at=clock_timestamp()
        where org_id=$1 and issuer=$2 and subject=$3 and client_id=$4 and key=$5 and version=$7
        returning key,version,value,updated_at"
    };
    let current = sqlx::query_as::<_, Memory>(common)
        .bind(user.org)
        .bind(&user.issuer)
        .bind(user.subject)
        .bind(&user.client)
        .bind(&key)
        .bind(&value)
        .bind(expected)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(current) = current else {
        if value.is_none()
            && let Some(version) = expected.checked_add(1)
            && let Some(marker) =
                deletion::prior(&mut tx, &user, "memory", &key, Some(version)).await?
        {
            let tombstone = sqlx::query_as::<_,Memory>("select key,version,value,updated_at from agent_memory
                where org_id=$1 and issuer=$2 and subject=$3 and client_id=$4 and key=$5 and version=$6 and value is null")
                .bind(user.org).bind(&user.issuer).bind(user.subject).bind(&user.client).bind(&key).bind(version)
                .fetch_optional(&mut *tx).await?;
            if let Some(tombstone) = tombstone {
                tx.commit().await?;
                deletion::archive(&app.db, &app.vault.db, &marker).await?;
                return Ok(Json(tombstone));
            }
        }
        return Err(Error::Conflict("VERSION_CONFLICT"));
    };
    let marker = if value.is_none() {
        Some(deletion::append(&mut tx, &user, "memory", &key, Some(current.version)).await?)
    } else {
        None
    };
    tx.commit().await?;
    if let Some(marker) = marker {
        deletion::archive(&app.db, &app.vault.db, &marker).await?;
    }
    Ok(Json(current))
}

#[cfg(test)]
mod error_response_tests {
    use super::*;

    #[tokio::test]
    async fn adds_error_fields_and_preserves_protocol_headers() -> anyhow::Result<()> {
        let app = Router::new()
            .route(
                "/nonce",
                get(|| async { Error::Nonce("test-nonce".into()) }),
            )
            .route("/busy", get(|| async { Error::Busy }))
            .route("/auth", get(|| async { Error::Unauthorized }))
            .route("/denied", get(|| async { Error::Forbidden }))
            .route("/hidden", get(|| async { Error::Hidden }))
            .layer(middleware::from_fn(error_envelope));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::new();
        let nonce = client.get(format!("http://{addr}/nonce")).send().await?;
        assert_eq!(nonce.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(nonce.headers()["dpop-nonce"], "test-nonce");
        assert_eq!(
            nonce.headers()["www-authenticate"],
            r#"DPoP error="use_dpop_nonce""#
        );
        let request_id = nonce.headers()["x-request-id"].to_str()?.to_owned();
        let body: Value = nonce.json().await?;
        assert_eq!(body["code"], "USE_DPOP_NONCE");
        assert_eq!(body["request_id"], request_id);
        assert_eq!(body["retryable"], false);
        let busy = client.get(format!("http://{addr}/busy")).send().await?;
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(busy.headers()["retry-after"], "10");
        let body: Value = busy.json().await?;
        assert_eq!(body["retry_after_ms"], 10_000);
        assert_eq!(body["retryable"], true);
        for (path, status, code) in [
            ("auth", StatusCode::UNAUTHORIZED, "UNAUTHENTICATED"),
            ("denied", StatusCode::FORBIDDEN, "PERMISSION_DENIED"),
            ("hidden", StatusCode::NOT_FOUND, "RESOURCE_NOT_VISIBLE"),
        ] {
            let response = client.get(format!("http://{addr}/{path}")).send().await?;
            assert_eq!(response.status(), status);
            assert_eq!(response.json::<Value>().await?["code"], code);
        }
        assert_eq!(Error::Unauthorized.run_code(), "AUTHORIZATION_REQUIRED");
        server.abort();
        Ok(())
    }
}
