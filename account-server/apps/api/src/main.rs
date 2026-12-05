mod admin;
mod authorize_limit;
mod browser;
mod client;
mod delegation;
mod delivery;
mod dpop;
mod internal;
mod maintenance;
mod mcp;
mod ops;
mod runtime;
mod token;

use account_identity::hash_password;
use account_oidc::{Signer, SigningKeys, Transit, VerificationKey};
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeMap, env, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    set_header::SetResponseHeaderLayer,
};
use url::Url;

type App = Arc<State>;
type Reply<T = Response> = std::result::Result<T, Failure>;

struct State {
    db: PgPool,
    login_db: PgPool,
    ticket_read_slots: Semaphore,
    authorize_limit: authorize_limit::Limit,
    token_limit: authorize_limit::Limit,
    issuer: String,
    keys: SigningKeys,
    admission_keys: dpop::AdmissionKeys,
    nonce_keys: dpop::NonceKeys,
    hmac: Vec<u8>,
    name_hmac: Vec<u8>,
    rate_hmac: Vec<u8>,
    compromised: account_identity::CompromisedPasswords,
    hash_slots: Semaphore,
    dummy_hash: String,
    resources: BTreeMap<String, String>,
    consent_organizations: BTreeMap<uuid::Uuid, String>,
    workbench_origin: String,
    resume_origins: Vec<String>,
    runtime: Arc<runtime::Runtime>,
    proxy_token: String,
    session_seconds: i64,
    delivery: Option<delivery::Delivery>,
}

struct Failure(StatusCode, Value, Option<u64>);

impl Failure {
    fn oauth(status: u16, error: &str) -> Self {
        Self(
            StatusCode::from_u16(status).expect("static status"),
            json!({"error":error}),
            None,
        )
    }

    fn api(status: u16, code: &str) -> Self {
        Self(
            StatusCode::from_u16(status).expect("static status"),
            json!({"code":code}),
            None,
        )
    }

    fn unavailable() -> Self {
        Self::api(503, "IDENTITY_UNAVAILABLE")
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let challenge = if self.1.get("error").and_then(Value::as_str) == Some("invalid_client") {
            "Basic realm=\"oauth\""
        } else {
            "Bearer"
        };
        let mut response = (self.0, Json(self.1)).into_response();
        if let Some(seconds) = self.2 {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        if self.0 == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(challenge),
            );
        }
        response
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        // Database error details can contain sensitive column values.
        tracing::error!(state = ?error.as_database_error().and_then(|e|e.code()), "account database operation failed");
        Self::unavailable()
    }
}

impl From<anyhow::Error> for Failure {
    fn from(_: anyhow::Error) -> Self {
        tracing::error!("account cryptography operation failed");
        Self::unavailable()
    }
}

async fn trace_account_request(
    axum::extract::State(app): axum::extract::State<App>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use tracing::Instrument;

    let request_id = uuid::Uuid::now_v7().to_string();
    let correlation_id = request
        .headers()
        .get("x-correlation-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .map(str::to_owned);
    let source_ref = browser::trusted_source(&app, request.headers()).map(|source| {
        format!(
            "ip-hmac:{}",
            hex::encode(account_identity::digest(
                &app.rate_hmac,
                "http-audit-source",
                &[&source]
            ))
        )
    });
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let span = tracing::info_span!("account_http", %request_id, ?correlation_id, ?route);
    let context = account_storage::AuditRequest {
        request_id: Some(request_id.clone()),
        correlation_id,
        source_ref,
    };
    let mut response = account_storage::with_audit_request(
        context,
        async move {
            let response = next.run(request).await;
            tracing::info!(status = %response.status(), "request completed");
            response
        }
        .instrument(span),
    )
    .await;
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&request_id).expect("UUID header"),
    );
    response
}

fn json_response(status: u16, value: Value) -> Response {
    (
        StatusCode::from_u16(status).expect("static status"),
        Json(value),
    )
        .into_response()
}

fn env_default(key: &str, value: &str) -> String {
    env::var(key).unwrap_or_else(|_| value.into())
}

fn issuer() -> Result<String> {
    let issuer = env::var("ACCOUNT_ISSUER").context("ACCOUNT_ISSUER")?;
    https_origin(issuer, "ACCOUNT_ISSUER")
}

fn https_origin(origin: String, variable: &str) -> Result<String> {
    let parsed = Url::parse(&origin).with_context(|| variable.to_owned())?;
    anyhow::ensure!(
        parsed.scheme() == "https"
            && parsed.host().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.path() == "/"
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && parsed.origin().ascii_serialization() == origin,
        "{variable} must be a canonical HTTPS origin"
    );
    Ok(origin)
}

fn resources(issuer: &str) -> Result<BTreeMap<String, String>> {
    let defaults = ["psi-api", "finance-api", "psi-account-admin", "agent-api"]
        .into_iter()
        .map(|aud| (format!("{issuer}/resources/{aud}"), aud.into()))
        .collect();
    let Some(raw) = env::var("ACCOUNT_RESOURCES_JSON").ok() else {
        return Ok(defaults);
    };
    let resources: BTreeMap<String, String> = serde_json::from_str(&raw)?;
    for (uri, audience) in &resources {
        let parsed = Url::parse(uri)?;
        anyhow::ensure!(
            parsed.host().is_some()
                && parsed.scheme() == "https"
                && parsed.fragment().is_none()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && client::identifier(audience),
            "invalid resource map"
        );
    }
    Ok(resources)
}

async fn pool(url: &str, max: u32) -> Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(2))
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("set statement_timeout='4s'")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("set lock_timeout='2s'")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await?)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = env::args().skip(1);
    if let Some(command) = args.next() {
        return ops::run(&command, args.collect()).await;
    }

    let issuer = issuer()?;
    let workbench_origin = match env_default("ACCOUNT_WORKBENCH_ORIGIN", "").as_str() {
        "" => issuer.clone(),
        origin => https_origin(origin.into(), "ACCOUNT_WORKBENCH_ORIGIN")?,
    };
    let mut resume_origins = vec![issuer.clone(), workbench_origin.clone()];
    for origin in env_default("ACCOUNT_RESUME_ORIGINS", "").split_ascii_whitespace() {
        resume_origins.push(https_origin(origin.into(), "ACCOUNT_RESUME_ORIGINS")?);
    }
    resume_origins.sort_unstable();
    resume_origins.dedup();
    let resources = resources(&issuer)?;
    let configured_names = env_default("ACCOUNT_CONSENT_ORGANIZATIONS_JSON", "{}");
    let consent_organizations: BTreeMap<uuid::Uuid, String> =
        serde_json::from_str(if configured_names.trim().is_empty() {
            "{}"
        } else {
            &configured_names
        })
        .context("ACCOUNT_CONSENT_ORGANIZATIONS_JSON")?;
    anyhow::ensure!(
        consent_organizations.values().all(|name| {
            !name.trim().is_empty()
                && name.chars().count() <= 160
                && !name.chars().any(char::is_control)
        }),
        "invalid organization name for consent"
    );
    let url = env::var("ACCOUNT_DATABASE_URL").context("ACCOUNT_DATABASE_URL")?;
    let runtime = runtime::Runtime::load()?;
    runtime.start().await;
    let proxy_token = env::var("ACCOUNT_PROXY_TOKEN").context("ACCOUNT_PROXY_TOKEN")?;
    anyhow::ensure!(
        proxy_token.len() >= 32,
        "ACCOUNT_PROXY_TOKEN must contain at least 32 bytes"
    );
    let session_seconds: i64 = env_default("ACCOUNT_SESSION_SECONDS", "28800").parse()?;
    anyhow::ensure!(
        (300..=86400).contains(&session_seconds),
        "invalid session duration"
    );
    let db = pool(&url, 12).await?;
    let delivery = delivery::Delivery::load(&db).await?;
    let state = Arc::new(State {
        delivery,
        proxy_token,
        session_seconds,
        issuer,
        resources,
        consent_organizations,
        workbench_origin,
        resume_origins,
        db,
        login_db: pool(&url, 4).await?,
        ticket_read_slots: Semaphore::new(4),
        authorize_limit: authorize_limit::Limit::new(),
        token_limit: authorize_limit::Limit::new(),
        keys: signing_keys().await?,
        admission_keys: dpop::admission_keys()?,
        nonce_keys: dpop::NonceKeys::load()?,
        hmac: hmac_key("ACCOUNT_HMAC_KEY")?,
        name_hmac: hmac_key("ACCOUNT_NAME_HMAC_KEY")?,
        rate_hmac: hmac_key("ACCOUNT_RATE_HMAC_KEY")?,
        compromised: compromised_passwords()?,
        dummy_hash: hash_password(&account_identity::random_token())?,
        hash_slots: Semaphore::new(4),
        runtime,
    });
    let origins = env_default("ACCOUNT_ALLOWED_ORIGINS", "")
        .split_ascii_whitespace()
        .map(HeaderValue::from_str)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            "dpop".parse()?,
            "idempotency-key".parse()?,
        ])
        .expose_headers([
            header::RETRY_AFTER,
            "dpop-nonce".parse()?,
            header::WWW_AUTHENTICATE,
        ]);
    let style_hash = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .encode(account_identity::sha256(browser::PAGE_CSS))
    };
    let csp = HeaderValue::from_str(&format!(
        "default-src 'none'; style-src 'sha256-{style_hash}'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
    ))?;
    let internal_state = state.clone();
    let delivery_state = state.clone();
    let resume_cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(
            state
                .resume_origins
                .iter()
                .map(|origin| HeaderValue::from_str(origin))
                .collect::<std::result::Result<Vec<_>, _>>()?,
        ))
        .allow_credentials(true)
        .allow_methods([axum::http::Method::POST])
        .allow_headers([header::CONTENT_TYPE]);
    let routes = Router::new()
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/readyz", get(ready))
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/oauth/authorize", get(browser::authorize))
        .route("/oauth/token", post(token::token))
        .route("/oauth/revoke", post(token::revoke))
        .route(
            "/oauth/logout",
            get(browser::logout_get).post(browser::logout_post),
        )
        .route("/session/login", post(browser::login))
        .route("/session/authorize", post(browser::consent))
        .route("/session/logout", post(browser::logout_confirm))
        .merge(admin::routes())
        .merge(client::routes())
        .layer(cors)
        .merge(
            Router::new()
                .route(
                    "/oauth/authorize/resume",
                    post(browser::resume_authorization),
                )
                .layer(resume_cors),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trace_account_request,
        ))
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            csp,
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .with_state(state);
    let listener =
        tokio::net::TcpListener::bind(env_default("ACCOUNT_BIND", "0.0.0.0:8080")).await?;
    tracing::info!(address=%listener.local_addr()?, "account service listening");
    let internal = internal::Config::load()?;
    let api = async {
        axum::serve(listener, routes)
            .with_graceful_shutdown(shutdown())
            .await?;
        Ok(())
    };
    tokio::try_join!(
        api,
        internal::serve(internal, internal_state),
        delivery::serve(delivery_state)
    )?;
    Ok(())
}

async fn shutdown() {
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register SIGTERM");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = sigterm.recv() => {} }
    }
}

async fn signing_keys() -> Result<SigningKeys> {
    let public = std::fs::read_to_string(env::var("ACCOUNT_PUBLIC_KEY")?)?;
    let current = VerificationKey::from_pem(&public)?;
    let mut public_keys = Vec::new();
    if let Ok(directory) = env::var("ACCOUNT_VERIFICATION_KEYS_DIR") {
        for item in std::fs::read_dir(directory)? {
            let file = item?.path();
            if file.extension().is_some_and(|extension| extension == "pem") {
                anyhow::ensure!(public_keys.len() < 32, "too many verification keys");
                public_keys.push(VerificationKey::from_pem(&std::fs::read_to_string(file)?)?);
            }
        }
    }
    let signer = if let Ok(endpoint) = env::var("ACCOUNT_TRANSIT_SIGN_URL") {
        let token = std::fs::read_to_string(env::var("ACCOUNT_TRANSIT_TOKEN_FILE")?)?;
        Signer::Transit(Transit::new(
            &endpoint,
            token.trim().to_owned(),
            env::var("ACCOUNT_TRANSIT_KEY_VERSION")?.parse()?,
        )?)
    } else {
        Signer::local(&std::fs::read(env::var("ACCOUNT_SIGNING_KEY")?)?)?
    };
    SigningKeys::new(signer, current, public_keys).await
}

fn hmac_key(name: &str) -> Result<Vec<u8>> {
    let key = hex::decode(env::var(name).with_context(|| format!("read {name}"))?)?;
    anyhow::ensure!(key.len() >= 32, "{name} must contain at least 32 bytes");
    Ok(key)
}

fn compromised_passwords() -> Result<account_identity::CompromisedPasswords> {
    let Ok(path) = env::var("ACCOUNT_COMPROMISED_PASSWORDS_SHA1") else {
        return Ok(Default::default());
    };
    let file = std::fs::File::open(path).context("open compromised password digest file")?;
    account_identity::CompromisedPasswords::load(std::io::BufReader::new(file))
}

async fn ready(axum::extract::State(app): axum::extract::State<App>) -> Reply<StatusCode> {
    sqlx::query("select id from account limit 0")
        .execute(&app.db)
        .await?;
    app.keys.probe().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn discovery(axum::extract::State(app): axum::extract::State<App>) -> Json<Value> {
    let issuer = &app.issuer;
    Json(json!({
        "issuer":issuer, "authorization_endpoint":format!("{issuer}/oauth/authorize"),
        "token_endpoint":format!("{issuer}/oauth/token"), "jwks_uri":format!("{issuer}/jwks"),
        "revocation_endpoint":format!("{issuer}/oauth/revoke"), "end_session_endpoint":format!("{issuer}/oauth/logout"),
        "response_types_supported":["code"], "response_modes_supported":["query"],
        "grant_types_supported":["authorization_code","refresh_token"],
        "subject_types_supported":["public"], "id_token_signing_alg_values_supported":["RS256"],
        "token_endpoint_auth_methods_supported":["none","client_secret_basic","client_secret_post"],
        "revocation_endpoint_auth_methods_supported":["none","client_secret_basic","client_secret_post"],
        "scopes_supported":["openid","offline_access","account.admin","account.read","client.write",crate::admin::ORGANIZATION_SCOPE,token::LOGIN_NAME_SCOPE],
        "claims_supported":["iss","sub","aud","exp","iat","auth_time","nonce","sid","preferred_username"],
        "dpop_signing_alg_values_supported":["ES256"],
        "code_challenge_methods_supported":["S256"]
    }))
}

async fn jwks(axum::extract::State(app): axum::extract::State<App>) -> Json<Value> {
    Json(app.keys.jwks())
}
