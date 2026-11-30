use crate::{
    App,
    auth::{self, Actor, Identity},
    error::Error,
    membership,
    read::{self, Params, Resource},
};
use anyhow::Context;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, header, request::Parts},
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
use serde_json::{Value, json};
use std::{io::Cursor, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
use uuid::Uuid;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

const AUDIENCE: &str = "finance-mcp";
const GATEWAY: &str = "agent-gateway";

#[derive(Clone)]
struct Mcp(App);
#[derive(Clone)]
struct Credential {
    identity: Identity,
    org: Uuid,
    headers: HeaderMap,
}

struct FinanceTool {
    name: &'static str,
    scope: &'static str,
    description: &'static str,
    resource: Resource,
    fields: &'static [&'static str],
    required: &'static [&'static str],
}

const TOOLS: &[FinanceTool] = &[
    FinanceTool {
        name: "finance_self_organization",
        scope: "finance.items.read",
        description: "核验当前主体在本企业的有效财务成员身份及角色",
        resource: Resource::Member,
        fields: &[],
        required: &[],
    },
    FinanceTool {
        name: "finance_open_items",
        scope: "finance.items.read",
        description: "查询应收应付往来，可对完整匹配范围统计金额或定位极值记录",
        resource: Resource::Open,
        fields: &[
            "book",
            "partner_id",
            "posting_id",
            "currency",
            "direction",
            "outstanding",
            "aggregate",
            "as_of",
            "cursor",
            "limit",
        ],
        required: &["book"],
    },
    FinanceTool {
        name: "finance_allocation_trace",
        scope: "finance.allocations.read",
        description: "查询核销和反核销记录",
        resource: Resource::Allocation,
        fields: &["item_id", "allocation_id", "as_of", "cursor", "limit"],
        required: &[],
    },
    FinanceTool {
        name: "finance_settlement_evidence",
        scope: "finance.allocations.read",
        description: "按已授权资金凭证读取实际资金来源、状态与核销证据",
        resource: Resource::Settlement,
        fields: &["settlement_id", "as_of"],
        required: &["settlement_id"],
    },
    FinanceTool {
        name: "finance_instruction_status",
        scope: "finance.instructions.read",
        description: "读取财务资金指令状态",
        resource: Resource::Instruction,
        fields: &["instruction_id", "include_refund_balance"],
        required: &["instruction_id"],
    },
    FinanceTool {
        name: "finance_differences",
        scope: "finance.differences.read",
        description: "查询有权查看的对账差异",
        resource: Resource::Difference,
        fields: &[
            "statement_date",
            "source",
            "reason_code",
            "status",
            "cursor",
            "limit",
        ],
        required: &[],
    },
    FinanceTool {
        name: "finance_member_scope",
        scope: "finance.member.read",
        description: "查询财务成员岗位并签发短时引用",
        resource: Resource::Member,
        fields: &["member_id", "include_target_ref"],
        required: &["member_id"],
    },
];

impl FinanceTool {
    fn allowed(&self, actor: &Actor, identity: &Identity) -> bool {
        identity.scopes.iter().any(|scope| scope == self.scope)
            && (self.name == "finance_self_organization"
                || actor.require(self.resource.read_roles()).is_ok())
    }

    fn tool(&self) -> Tool {
        let properties: serde_json::Map<String, Value> = self
            .fields
            .iter()
            .map(|field| {
                (
                    (*field).into(),
                    match *field {
                        "limit" => json!({"type":"integer","minimum":1,"maximum":200}),
                        "include_target_ref" | "include_refund_balance" | "outstanding" => {
                            json!({"type":"boolean"})
                        }
                        "book" => json!({"type":"string","enum":["customer","supplier"]}),
                        "direction" => json!({"type":"string","enum":["debit","credit"]}),
                        "aggregate" => json!({"type":"object","additionalProperties":false,
                        "required":["operation","field"],"properties":{
                            "operation":{"enum":["sum","count","min","max"]},
                            "field":{"enum":["original_minor","applied_minor","unapplied_minor"]},
                            "include_record":{"type":"boolean"}
                        }}),
                        "item_id" | "allocation_id" | "instruction_id" | "member_id"
                        | "partner_id" | "posting_id" | "settlement_id" => {
                            json!({"type":"string","format":"uuid"})
                        }
                        "as_of" => json!({"type":"string","format":"date-time"}),
                        "statement_date" => json!({"type":"string","format":"date"}),
                        _ => json!({"type":"string"}),
                    },
                )
            })
            .collect();
        let mut schema = json!({"type":"object","additionalProperties":false,"properties":properties,"required":self.required});
        if matches!(self.resource, Resource::Allocation) {
            schema["oneOf"] = json!([{"required":["item_id"]},{"required":["allocation_id"]}]);
        }
        if matches!(self.resource, Resource::Open) {
            schema["if"] = json!({"required":["aggregate"]});
            schema["then"] = json!({"required":["direction"],"not":{"anyOf":[{"required":["cursor"]},{"required":["limit"]}]}});
        }
        Tool::new(
            self.name,
            self.description,
            Arc::new(schema.as_object().expect("MCP tool schema").clone()),
        )
    }
}

fn credential(context: &RequestContext<RoleServer>) -> Result<&Credential, McpError> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Credential>())
        .ok_or_else(|| McpError::invalid_request("UNAUTHENTICATED", None))
}

fn mcp_error(error: Error) -> McpError {
    if error.status.is_server_error() {
        McpError::internal_error(error.code, None)
    } else {
        McpError::invalid_params(error.code, None)
    }
}
fn db_error(error: sqlx::Error) -> McpError {
    mcp_error(error.into())
}
fn invalid() -> McpError {
    McpError::invalid_params("INVALID_ARGUMENTS", None)
}

async fn require_ticket(State(Mcp(app)): State<Mcp>, mut request: Request, next: Next) -> Response {
    if request.headers().contains_key(header::ORIGIN) {
        return Error::forbidden().into_response();
    }
    let mut headers = HeaderMap::new();
    if let Some(token) = request.headers().get(header::AUTHORIZATION) {
        headers.insert(header::AUTHORIZATION, token.clone());
    }
    let identity = match auth::authenticate(&app, &headers, AUDIENCE).await {
        Ok(user) if user.actor == GATEWAY => user,
        Ok(_) => return Error::auth().into_response(),
        Err(error) => return error.into_response(),
    };
    let Some(org) = identity.org_scope else {
        return Error::auth().into_response();
    };
    request.extensions_mut().insert(Credential {
        identity,
        org,
        headers,
    });
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new(
                "psi-finance",
                env!("CARGO_PKG_VERSION"),
            ))
    }

    async fn list_tools(
        &self,
        page: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        if page.is_some_and(|page| page.cursor.is_some()) {
            return Err(invalid());
        }
        let Credential { identity, org, .. } = credential(&context)?;
        let mut tx = self.0.db.begin().await.map_err(db_error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let actor = auth::actor(&mut tx, identity, *org, false)
            .await
            .map_err(mcp_error)?;
        Ok(ListToolsResult::with_all_items(
            TOOLS
                .iter()
                .filter(|tool| tool.allowed(&actor, identity))
                .map(FinanceTool::tool)
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cred = credential(&context)?;
        let tool = TOOLS
            .iter()
            .find(|tool| tool.name == request.name.as_ref())
            .ok_or_else(invalid)?;
        let mut args = request.arguments.unwrap_or_default();
        if args.keys().any(|key| !tool.fields.contains(&key.as_str()))
            || tool.required.iter().any(|key| !args.contains_key(*key))
            || matches!(tool.resource, Resource::Allocation)
                && (args.contains_key("allocation_id") == args.contains_key("item_id"))
        {
            return Err(invalid());
        }
        let mut target = None;
        for name in [
            "allocation_id",
            "instruction_id",
            "member_id",
            "settlement_id",
        ] {
            if let Some(value) = args.remove(name) {
                target = Some(
                    value
                        .as_str()
                        .and_then(|s| Uuid::parse_str(s).ok())
                        .ok_or_else(invalid)?,
                );
            }
        }
        let reference = match args.remove("include_target_ref") {
            Some(value) => value.as_bool().ok_or_else(invalid)?,
            None => false,
        };
        let refund_balance = args
            .remove("include_refund_balance")
            .map(|value| value.as_bool().ok_or_else(invalid))
            .transpose()?;
        let aggregate_scope = args.contains_key("aggregate").then(|| json!(&args));
        let aggregate = args
            .remove("aggregate")
            .map(|value| serde_json::from_value(value).map_err(|_| invalid()))
            .transpose()?;
        let mut params = Params::new();
        for (name, value) in args {
            let text = match name.as_str() {
                "limit" => value.as_i64().map(|n| n.to_string()),
                "outstanding" => value.as_bool().map(|flag| flag.to_string()),
                _ => value.as_str().map(str::to_owned),
            }
            .ok_or_else(invalid)?;
            params.insert(name, text);
        }
        if matches!(tool.resource, Resource::Instruction) {
            params.insert("include_channel".into(), "true".into());
        }
        let mut tx = self.0.db.begin().await.map_err(db_error)?;
        let historical = params.contains_key("as_of");
        if !reference && !historical {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        let actor = auth::actor(&mut tx, &cred.identity, cred.org, reference || historical)
            .await
            .map_err(mcp_error)?;
        if !tool.allowed(&actor, &cred.identity) {
            return Err(mcp_error(Error::forbidden()));
        }
        let mut payload = if tool.name == "finance_self_organization" {
            json!({"org_id":cred.org,"active":true,"roles":actor.roles})
        } else if let Some(aggregate) = aggregate {
            let mut payload =
                read::aggregate_open_items(&self.0, &mut tx, &actor, params, aggregate)
                    .await
                    .map_err(mcp_error)?;
            payload["scope"] = aggregate_scope.expect("aggregate scope was captured");
            payload
        } else {
            read::resource(&self.0, &mut tx, &actor, tool.resource, target, params)
                .await
                .map_err(mcp_error)?
        };
        if refund_balance == Some(false)
            && let Some(channel) = payload.get_mut("channel").and_then(Value::as_object_mut)
        {
            channel.remove("refund_balance");
        }
        if matches!(tool.resource, Resource::Settlement) {
            if let Some(fields) = payload.as_object_mut() {
                fields.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "settlement_id"
                            | "status"
                            | "source"
                            | "book"
                            | "direction"
                            | "currency"
                            | "amount_minor"
                            | "applied_minor"
                            | "simulated"
                            | "booked_at"
                            | "bank_business_date"
                            | "reversal_of"
                            | "instruction_id"
                            | "mode"
                            | "snapshot_id"
                            | "cutoff"
                    )
                });
            }
        }
        if reference && let Some(id) = target {
            let details = membership::target_ref(&mut tx, &actor, id)
                .await
                .map_err(mcp_error)?;
            payload["target_ref"] = details["target_ref"].clone();
        }
        if matches!(tool.resource, Resource::Instruction)
            && let Some(id) = payload["settlement_id"]
                .as_str()
                .and_then(|v| Uuid::parse_str(v).ok())
        {
            let settlement = read::resource(
                &self.0,
                &mut tx,
                &actor,
                Resource::Settlement,
                Some(id),
                Params::new(),
            )
            .await
            .map_err(mcp_error)?;
            payload["applied_minor"] = settlement["applied_minor"].clone();
        }
        let identity = auth::authenticate(&self.0, &cred.headers, AUDIENCE)
            .await
            .map_err(mcp_error)?;
        if identity.actor != GATEWAY
            || identity.org_scope != Some(cred.org)
            || identity.subject != cred.identity.subject
            || identity.issuer != cred.identity.issuer
            || !tool.allowed(&actor, &identity)
        {
            return Err(mcp_error(Error::forbidden()));
        }
        tx.commit().await.map_err(db_error)?;
        Ok(
            CallToolResult::structured(json!({"source":"finance-server","coverage":"complete",
            "read_at":chrono::Utc::now(),"data":payload}))
            .into(),
        )
    }
}

pub async fn run_mcp(
    app: App,
    address: SocketAddr,
    ca: Vec<u8>,
    certificate: Vec<u8>,
    key: Vec<u8>,
) -> anyhow::Result<()> {
    let mut roots = rustls::RootCertStore::empty();
    for ca in rustls_pemfile::certs(&mut Cursor::new(ca)) {
        roots.add(ca?)?;
    }
    let chain =
        rustls_pemfile::certs(&mut Cursor::new(certificate)).collect::<Result<Vec<_>, _>>()?;
    let key =
        rustls_pemfile::private_key(&mut Cursor::new(key))?.context("missing MCP private key")?;
    let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
    let mut tls = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)?;
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let mut hosts = vec![
        "finance".to_owned(),
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
    ];
    if let Ok(list) = std::env::var("FINANCE_MCP_ALLOWED_HOSTS") {
        hosts.extend(list.split_whitespace().map(str::to_owned));
    }
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_allowed_hosts(hosts)
        .with_max_request_body_bytes(16 * 1024);
    let state = Mcp(app);
    let handler = state.clone();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let routes = Router::new()
        .route_service("/mcp", service)
        .layer(middleware::from_fn_with_state(state, require_ticket));
    let listener = TcpListener::bind(address).await?;
    let capacity = Arc::new(Semaphore::new(128));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            result = listener.accept() => {
                let (stream,_)=result?;
                let Ok(permit)=capacity.clone().try_acquire_owned() else {continue};
                let acceptor=acceptor.clone();
                let service=TowerToHyperService::new(routes.clone());
                tasks.spawn(async move {
                    let _permit=permit;
                    let Ok(Ok(stream))=tokio::time::timeout(Duration::from_secs(5),acceptor.accept(stream)).await else {return};
                    let is_gateway=stream.get_ref().1.peer_certificates().and_then(|chain|chain.first())
                        .and_then(|cert|parse_x509_certificate(cert.as_ref()).ok())
                        .and_then(|(_,cert)|cert.subject_alternative_name().ok().flatten()
                           .map(|names|names.value.general_names.iter()
                                .any(|name|matches!(name,GeneralName::URI("spiffe://psi.local/agent-gateway")))))
                        .unwrap_or(false);
                    if is_gateway {
                        let _=Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(stream),service).await;
                    }
                });
            }
        }
    }
}
