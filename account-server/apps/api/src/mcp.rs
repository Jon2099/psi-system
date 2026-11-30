use crate::{
    App, admin, delegation,
    internal::{self, Config, directory},
};
use account_storage::now;
use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rmcp::{
    ErrorData as McpError, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer},
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use rustls::server::WebPkiClientVerifier;
use serde_json::json;
use std::{collections::BTreeMap, env, io::Cursor, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
use tonic::transport::{Channel, Endpoint};
use uuid::Uuid;

const SELF_SCOPE: &str = "account.self.read";
const DIRECTORY_SCOPE: &str = "account.directory.read";
const SELF_TOOL: &str = "account_self_status";
const DIRECTORY_TOOL: &str = "account_subject_status";

#[derive(Default)]
pub struct Directories(BTreeMap<&'static str, Channel>);

impl Directories {
    pub fn load(ca: &[u8]) -> Result<Self> {
        let mut sources = BTreeMap::new();
        for (actor, key) in [
            ("psi-server", "ACCOUNT_PSI_DIRECTORY_URL"),
            ("finance-server", "ACCOUNT_FINANCE_DIRECTORY_URL"),
        ] {
            if let Ok(url) = env::var(key) {
                anyhow::ensure!(crate::client::https_uri(&url), "invalid directory endpoint");
                let cert = std::fs::read(env::var("ACCOUNT_DIRECTORY_CLIENT_CERT")?)?;
                let key = std::fs::read(env::var("ACCOUNT_DIRECTORY_CLIENT_KEY")?)?;
                let channel = Endpoint::from_shared(url)?
                    .tls_config(internal::client_tls(ca, cert, key))?
                    .timeout(Duration::from_secs(2))
                    .connect_timeout(Duration::from_secs(2))
                    .connect_lazy();
                sources.insert(actor, channel);
            }
        }
        Ok(Self(sources))
    }
}

#[derive(Clone)]
struct McpState {
    app: App,
    config: Arc<Config>,
}

#[derive(Clone)]
struct Credential {
    raw: Arc<str>,
    active: Arc<delegation::Active>,
}

async fn enabled(app: &App, sub: Uuid) -> Result<bool, McpError> {
    let _permit = app.ticket_read_slots.try_acquire().map_err(|_| failure())?;
    sqlx::query_scalar(
        "select exists(select 1 from account_admin where account_id=$1 and revoked_at is null and authority='account_operator')",
    )
    .bind(sub)
    .fetch_one(&app.db)
    .await
    .map_err(|_| failure())
}

async fn require_ticket(State(state): State<McpState>, mut req: Request, next: Next) -> Response {
    if req.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.extensions().get::<&'static str>() != Some(&delegation::GATEWAY) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(raw) = admin::bearer(req.headers()).map(Arc::<str>::from) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let active = {
        let Ok(_permit) = state.app.ticket_read_slots.try_acquire() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let Ok(mut conn) = state.app.db.acquire().await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        match delegation::active(&mut conn, &raw, "account-mcp").await {
            Ok(Some(active)) if active.actor_client == delegation::GATEWAY => active,
            Ok(_) => return StatusCode::UNAUTHORIZED.into_response(),
            Err(error) => {
                internal::db_status(error);
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
        }
    };
    req.extensions_mut().insert(Credential {
        raw,
        active: Arc::new(active),
    });
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

fn credential(ctx: &RequestContext<RoleServer>) -> Result<&Credential, McpError> {
    ctx.extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Credential>())
        .ok_or_else(|| McpError::invalid_request("UNAUTHENTICATED", None))
}

fn has_scope(ticket: &delegation::Active, scope: &str) -> bool {
    ticket.scopes.iter().any(|value| value == scope)
}

fn tool(name: &'static str, description: &'static str, directory: bool) -> Tool {
    let schema = if directory {
        json!({"type":"object","additionalProperties":false,
            "properties":{"target_ref":{"type":"string","maxLength":4096}},"required":["target_ref"]})
    } else {
        json!({"type":"object","additionalProperties":false})
    };
    Tool::new(
        name,
        description,
        Arc::new(schema.as_object().expect("schema object").clone()),
    )
}

fn failure() -> McpError {
    McpError::internal_error("SOURCE_UNAVAILABLE", None)
}
fn hidden() -> McpError {
    McpError::invalid_request("TARGET_NOT_VISIBLE", None)
}
fn denied() -> McpError {
    McpError::invalid_request("FORBIDDEN", None)
}

impl ServerHandler for McpState {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new(
                "psi-account",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    async fn list_tools(
        &self,
        page: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        if page.is_some_and(|page| page.cursor.is_some()) {
            return Err(McpError::invalid_params("INVALID_CURSOR", None));
        }
        let ticket = &credential(&context)?.active;
        let mut tools = Vec::new();
        if has_scope(ticket, SELF_SCOPE) {
            tools.push(tool(SELF_TOOL, "读取当前账号状态", false));
        }
        if has_scope(ticket, DIRECTORY_SCOPE)
            && enabled(&self.app, ticket.subject).await?
            && !self.config.directories.0.is_empty()
        {
            tools.push(tool(
                DIRECTORY_TOOL,
                "凭业务域签发的成员引用读取指定账号状态",
                true,
            ));
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cred = credential(&context)?;
        let ticket = &cred.active;
        let arguments = request.arguments.unwrap_or_default();
        let target = match request.name.as_ref() {
            SELF_TOOL => {
                if !has_scope(ticket, SELF_SCOPE) {
                    return Err(denied());
                }
                if !arguments.is_empty() {
                    return Err(McpError::invalid_params("INVALID_ARGUMENTS", None));
                }
                ticket.subject
            }
            DIRECTORY_TOOL => {
                if !has_scope(ticket, DIRECTORY_SCOPE)
                    || !enabled(&self.app, ticket.subject).await?
                {
                    return Err(denied());
                }
                let reference = arguments
                    .get("target_ref")
                    .and_then(|r| r.as_str())
                    .filter(|r| {
                        arguments.len() == 1
                            && r.len() <= 4096
                            && r.bytes().all(|b| b.is_ascii_graphic())
                    })
                    .ok_or_else(|| McpError::invalid_params("INVALID_TARGET_REF", None))?;
                let (source, _) = reference.split_once(':').ok_or_else(hidden)?;
                let channel = self.config.directories.0.get(source).ok_or_else(hidden)?;
                internal::charge(&self.app, "mcp_directory", &ticket.subject.to_string(), 60)
                    .await
                    .map_err(|status| {
                        if status.code() == tonic::Code::ResourceExhausted {
                            McpError::invalid_request("RATE_LIMITED", None)
                        } else {
                            failure()
                        }
                    })?;
                let mut client =
                    directory::member_scope_service_client::MemberScopeServiceClient::new(
                        channel.clone(),
                    );
                let mut rpc = tonic::Request::new(directory::ValidateTargetRefRequest {
                    target_ref: reference.into(),
                    caller_issuer: self.app.issuer.clone(),
                    caller_subject: ticket.subject.to_string(),
                    org_id: ticket.org_id.to_string(),
                    audience: "account-mcp".into(),
                });
                rpc.set_timeout(Duration::from_secs(2));
                let result = client
                    .validate_target_ref(rpc)
                    .await
                    .map_err(|status| match status.code() {
                        tonic::Code::NotFound
                        | tonic::Code::PermissionDenied
                        | tonic::Code::InvalidArgument => hidden(),
                        _ => failure(),
                    })?
                    .into_inner();
                let reference_digest = hex::encode(account_identity::digest(
                    &self.app.hmac,
                    "mcp-target-ref",
                    &[reference],
                ));
                tracing::info!(source,%reference_digest,visible=result.visible,"account directory reference checked");
                if !result.visible || result.issuer != self.app.issuer {
                    return Err(hidden());
                }
                Uuid::parse_str(&result.subject).map_err(|_| failure())?
            }
            _ => return Err(McpError::invalid_params("UNKNOWN_TOOL", None)),
        };

        let _permit = self
            .app
            .ticket_read_slots
            .try_acquire()
            .map_err(|_| failure())?;
        let mut tx = self.app.db.begin().await.map_err(|_| failure())?;
        sqlx::query("set transaction isolation level repeatable read read only")
            .execute(&mut *tx)
            .await
            .map_err(|_| failure())?;
        delegation::active(&mut tx, &cred.raw, "account-mcp")
            .await
            .map_err(|_| failure())?
            .filter(|active| active.id == ticket.id)
            .ok_or_else(denied)?;
        if request.name == DIRECTORY_TOOL {
            let enabled: bool = sqlx::query_scalar("select exists(select 1 from account_admin where account_id=$1 and revoked_at is null and authority='account_operator')")
                .bind(ticket.subject).fetch_one(&mut *tx).await.map_err(|_|failure())?;
            if !enabled {
                return Err(denied());
            }
        }
        let status: String = sqlx::query_scalar("select status from account where id=$1")
            .bind(target)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| failure())?
            .ok_or_else(hidden)?;
        let observed = now(&mut tx).await.map_err(|_| failure())?;
        tx.commit().await.map_err(|_| failure())?;
        let evidence = hex::encode(account_identity::digest(
            &self.app.hmac,
            "mcp-account-observation",
            &[&target.to_string(), &observed.to_rfc3339(), &status],
        ));
        Ok(CallToolResult::structured(json!({
            "source":"account-server","issuer":self.app.issuer,"subject":target,"status":status,
            "read_at":observed,"coverage":"complete","evidence_ref":evidence,
        }))
        .into())
    }
}

pub async fn serve(config: Arc<Config>, app: App) -> Result<()> {
    let mut roots = rustls::RootCertStore::empty();
    for ca in rustls_pemfile::certs(&mut Cursor::new(&config.ca)) {
        roots.add(ca?)?;
    }
    let certs = rustls_pemfile::certs(&mut Cursor::new(&config.server_cert))
        .collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut Cursor::new(&config.server_key))?
        .context("MCP TLS key missing")?;
    let mut tls = rustls::ServerConfig::builder()
        .with_client_cert_verifier(WebPkiClientVerifier::builder(Arc::new(roots)).build()?)
        .with_single_cert(certs, key)?;
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let mut hosts = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "account".to_owned(),
    ];
    if let Ok(extra) = env::var("ACCOUNT_MCP_ALLOWED_HOSTS") {
        hosts.extend(extra.split_ascii_whitespace().map(str::to_owned));
    }
    let transport = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_allowed_hosts(hosts)
        .with_max_request_body_bytes(16 * 1024);
    let state = McpState {
        app,
        config: config.clone(),
    };
    let handlers = state.clone();
    let service = StreamableHttpService::new(
        move || Ok(handlers.clone()),
        Arc::new(LocalSessionManager::default()),
        transport,
    );
    let routes = Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(state, require_ticket));
    let listener = TcpListener::bind(config.mcp).await?;
    let connection_budget = Arc::new(Semaphore::new(128));
    let mut jobs = tokio::task::JoinSet::new();
    let shutdown = crate::shutdown();
    tokio::pin!(shutdown);
    tracing::info!(address=%config.mcp,"account MCP listening");
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            result = listener.accept() => {
                let (stream,_) = result?;
                let Ok(guard) = connection_budget.clone().try_acquire_owned() else { continue; };
                let acceptor = acceptor.clone();
                let routes = routes.clone();
                let prefix = config.prefix.clone();
                jobs.spawn(async move {
                    let _guard = guard;
                    let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(5),acceptor.accept(stream)).await else { return; };
                    let peer = stream.get_ref().1.peer_certificates().and_then(|chain|chain.first())
                        .and_then(|cert|internal::peer_name(cert.as_ref(),&prefix));
                    let Some(peer) = peer else { return; };
                    let router = routes.layer(axum::Extension(peer));
                    let service = TowerToHyperService::new(router);
                    let _ = Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(stream),service).await;
                });
            }
        }
    }
    jobs.shutdown().await;
    Ok(())
}
