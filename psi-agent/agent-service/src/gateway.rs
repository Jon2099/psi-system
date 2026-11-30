use crate::{
    api::Error,
    auth::{Accounts, Credential, Principal, one},
    business::Tool,
    setting,
    transport::{Tls, https, json_body, readiness, serve_probes},
};
use account_delegation_client::{AdmissionOperation, DelegationClient};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    future::Future,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;
use tonic::transport::Endpoint;
use uuid::Uuid;

const VERSION: &str = "2025-11-25";
const MAX_RESPONSE: usize = 1_048_576;
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const SOURCE_SETTINGS: [(&str, &str); 4] = [
    ("psi-server", "AGENT_PSI_MCP_URL"),
    ("finance-server", "AGENT_FINANCE_MCP_URL"),
    ("account-server", "AGENT_ACCOUNT_MCP_URL"),
    ("payment-server", "AGENT_PAYMENT_MCP_URL"),
];

#[derive(Clone)]
pub struct WorkerTools {
    pub client: Client,
    pub gateway: Url,
    pub delegation: DelegationClient,
}

#[derive(Default)]
pub struct AvailableTools {
    pub tools: Vec<Tool>,
    pub inventory_cost: Option<bool>,
    pub incomplete: bool,
}

impl WorkerTools {
    pub async fn available_tools(
        &self,
        credential: &Credential,
        op: &AdmissionOperation,
    ) -> Result<AvailableTools, Error> {
        let scopes: Vec<_> = Tool::ALL
            .into_iter()
            .filter_map(|tool| tool.delegated_scopes(&credential.scopes))
            .flatten()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if scopes.is_empty() {
            return Ok(AvailableTools::default());
        }
        let ticket = self.ticket(credential, op, &scopes).await?;
        let reply = mcp_request(
            &self.client,
            &self.gateway,
            ticket.bearer(),
            credential.org,
            list_request(),
            async { Ok(()) },
        )
        .await?;
        let incomplete = reply["_meta"]["permissionsIncomplete"]
            .as_bool()
            .ok_or(Error::Unavailable)?;
        let items = reply["tools"].as_array().ok_or(Error::Unavailable)?;
        let tools: Vec<_> = items
            .iter()
            .filter_map(|item| Tool::by_name(item["name"].as_str()?))
            .filter(|tool| tool.delegated_scopes(&credential.scopes).is_some())
            .collect();
        let inventory_cost = tools
            .contains(&Tool::InventoryPeriodSummary)
            .then(|| {
                items
                    .iter()
                    .find(|item| item["name"] == Tool::InventoryPeriodSummary.name())
                    .and_then(|item| item["_meta"]["inventoryCostVisible"].as_bool())
            })
            .flatten();
        Ok(AvailableTools {
            tools,
            inventory_cost,
            incomplete,
        })
    }

    async fn ticket(
        &self,
        credential: &Credential,
        op: &AdmissionOperation,
        scopes: &[String],
    ) -> Result<Arc<account_delegation_client::Ticket>, Error> {
        let grant = credential.context();
        match &credential.receipt {
            Some(receipt) => {
                self.delegation
                    .verified_ticket(grant, &credential.token, scopes, receipt, op)
                    .await
            }
            None => {
                self.delegation
                    .ticket(grant, &credential.token, "agent-mcp", scopes)
                    .await
            }
        }
        .map_err(exchange_error)
    }

    pub async fn call(
        &self,
        credential: &Credential,
        op: &AdmissionOperation,
        tool: Tool,
        args: &Value,
    ) -> Result<Value, Error> {
        self.call_at(&self.gateway, credential, op, tool, args, |_| async {
            Ok(())
        })
        .await
    }

    pub async fn call_budgeted<Fut: Future<Output = Result<(), Error>> + Send>(
        &self,
        credential: &Credential,
        op: &AdmissionOperation,
        tool: Tool,
        args: &Value,
        authorize_send: impl FnMut(bool) -> Fut + Send,
    ) -> Result<Value, Error> {
        let mut gateway = self.gateway.clone();
        gateway.set_path(&format!(
            "{}/budgeted",
            self.gateway.path().trim_end_matches('/')
        ));
        self.call_at(&gateway, credential, op, tool, args, authorize_send)
            .await
    }

    async fn call_at<Fut: Future<Output = Result<(), Error>> + Send>(
        &self,
        gateway: &Url,
        credential: &Credential,
        op: &AdmissionOperation,
        tool: Tool,
        args: &Value,
        mut authorize_send: impl FnMut(bool) -> Fut + Send,
    ) -> Result<Value, Error> {
        let scopes = tool
            .delegated_scopes(&credential.scopes)
            .ok_or(Error::Forbidden)?;
        // A failed handshake may renew the ticket before a tool request has been sent.
        let mut sent = false;
        for attempt in 0..2 {
            let ticket = self.ticket(credential, op, &scopes).await?;
            let result = mcp(
                &self.client,
                gateway,
                ticket.bearer(),
                credential.org,
                tool,
                args,
                async {
                    authorize_send(sent).await?;
                    sent = true;
                    Ok(())
                },
            )
            .await;
            if matches!(result, Err(Error::Unauthorized)) {
                self.delegation.discard(&ticket);
                if attempt == 0 {
                    continue;
                }
            }
            return result;
        }
        Err(Error::Unauthorized)
    }
}

fn exchange_error(status: tonic::Status) -> Error {
    match status.code() {
        tonic::Code::Unauthenticated => Error::Unauthorized,
        tonic::Code::PermissionDenied => Error::Forbidden,
        _ => {
            tracing::debug!(
                rpc_code = ?status.code(),
                busy = status.message() == "EXCHANGE_BUSY",
                "agent delegated ticket unavailable"
            );
            Error::Unavailable
        }
    }
}

struct Source {
    url: Url,
    slots: Semaphore,
    membership_slots: Semaphore,
}

#[derive(Clone)]
struct Gateway {
    client: Client,
    accounts: Accounts,
    delegation: DelegationClient,
    sources: Arc<HashMap<&'static str, Source>>,
}

pub async fn serve() -> anyhow::Result<()> {
    let tls = Tls::load()?;
    let account = tls.account_endpoint()?;
    let channel = account.connect_lazy();
    let mut sources = HashMap::new();
    for (name, key) in SOURCE_SETTINGS {
        if let Ok(url) = setting(key) {
            sources.insert(
                name,
                Source {
                    url: https(&url)?,
                    slots: Semaphore::new(8),
                    membership_slots: Semaphore::new(2),
                },
            );
        }
    }
    let state = Gateway {
        client: tls.http()?,
        accounts: Accounts::new(channel.clone())?,
        delegation: DelegationClient::gateway(channel),
        sources: Arc::new(sources),
    };
    let router = Router::new()
        .route("/mcp", post(handle))
        .route("/mcp/budgeted", post(handle))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(state.clone());
    let listener = tls.bind(&setting("AGENT_INTERNAL_BIND")?).await?;
    let probes = Router::new()
        .route("/readyz", get(ready))
        .route("/dependencies", get(dependencies))
        .with_state((account, state));
    tokio::select! {
        result = listener.serve("agent-worker", router) => result,
        result = serve_probes(probes) => result,
    }
}

async fn account_reachable(endpoint: Endpoint) -> bool {
    tokio::time::timeout(PROBE_TIMEOUT, endpoint.connect())
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn ready(State((account, _)): State<(Endpoint, Gateway)>) -> (StatusCode, Json<Value>) {
    readiness(account_reachable(account).await)
}

async fn dependencies(State((account, gateway)): State<(Endpoint, Gateway)>) -> Json<Value> {
    let sources = futures_util::future::join_all(SOURCE_SETTINGS.map(|(name, _)| {
        let source = gateway.sources.get(name);
        let client = &gateway.client;
        async move {
            let Some(source) = source else {
                return (name, "not_configured");
            };
            let result = client
                .head(source.url.clone())
                .timeout(PROBE_TIMEOUT)
                .send()
                .await;
            let reachable = result.is_ok_and(|response| {
                response.status().is_success()
                    || matches!(
                        response.status(),
                        StatusCode::UNAUTHORIZED
                            | StatusCode::FORBIDDEN
                            | StatusCode::METHOD_NOT_ALLOWED
                    )
            });
            (
                name,
                if reachable {
                    "reachable"
                } else {
                    "unavailable"
                },
            )
        }
    }));
    let (account, sources) = tokio::join!(account_reachable(account), sources);
    Json(json!({
        "account_grpc": if account { "reachable" } else { "unavailable" },
        "sources": sources.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
    }))
}

async fn handle(
    State(state): State<Gateway>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Result<Response, Error> {
    let token = one(&headers, "authorization")
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(Error::Unauthorized)?;
    let data = state
        .accounts
        .inspect(token, "agent-mcp", "agent-worker")
        .await?;
    if data.token_type != "Bearer" {
        return Err(Error::Unauthorized);
    }
    let user = Principal::from_ticket(data, token)?;
    if one(&headers, "x-org-id").and_then(|id| Uuid::parse_str(id).ok()) != Some(user.org) {
        return Err(Error::Forbidden);
    }
    if request["jsonrpc"] != "2.0" {
        return Err(Error::Invalid);
    }
    let id = request["id"].clone();
    if request["method"] == "notifications/initialized" && id.is_null() {
        return Ok(StatusCode::ACCEPTED.into_response());
    }
    if !id.is_number() && !id.is_string() {
        return Err(Error::Invalid);
    }
    let result = match request["method"].as_str() {
        Some("initialize") => {
            if request["params"]["protocolVersion"] != VERSION {
                return Err(Error::Invalid);
            }
            Ok(
                json!({"protocolVersion":VERSION,"capabilities":{"tools":{}},
                "serverInfo":{"name":"psi-agent-gateway","version":env!("CARGO_PKG_VERSION")}}),
            )
        }
        Some("tools/list") => state.available_tools(&user).await,
        Some("tools/call") => {
            let tool = request["params"]["name"]
                .as_str()
                .and_then(Tool::by_name)
                .ok_or(Error::Invalid)?;
            let args = &request["params"]["arguments"];
            tool.validate(args)?;
            state
                .forward(user, tool, args, uri.path() != "/mcp/budgeted")
                .await
                .map(|value| json!({"structuredContent":value,"content":[]}))
        }
        _ => Err(Error::Invalid),
    };
    let output = match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(Error::Unauthorized) => return Err(Error::Unauthorized),
        Err(error) => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error.code()}})
        }
    };
    Ok(Json(output).into_response())
}

impl Gateway {
    async fn available_tools(&self, user: &Principal) -> Result<Value, Error> {
        let grant = account_delegation_client::GrantContext {
            grant_id: user.grant,
            subject: user.subject,
            org_id: user.org,
        };
        let results =
            futures_util::future::join_all(self.sources.iter().map(|(&name, source)| async move {
                let allowed: Vec<_> = Tool::ALL
                    .into_iter()
                    .filter(|tool| {
                        tool.source() == name && tool.delegated_scopes(&user.scopes).is_some()
                    })
                    .collect();
                let Some(first) = allowed.first() else {
                    return Ok(Vec::new());
                };
                let scopes: Vec<_> = allowed
                    .iter()
                    .filter_map(|tool| tool.delegated_scopes(&user.scopes))
                    .flatten()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let _permit = source
                    .membership_slots
                    .try_acquire()
                    .map_err(|_| Error::Unavailable)?;
                let ticket = self
                    .delegation
                    .ticket(grant, &user.token, first.audience(), &scopes)
                    .await
                    .map_err(exchange_error)?;
                let reply = mcp_request(
                    &self.client,
                    &source.url,
                    ticket.bearer(),
                    user.org,
                    list_request(),
                    async { Ok(()) },
                )
                .await?;
                let items = reply["tools"].as_array().ok_or(Error::Unavailable)?;
                if !reply["nextCursor"].is_null() {
                    return Err(Error::Unavailable);
                }
                Ok(allowed
                    .into_iter()
                    .filter_map(|tool| {
                        let item = items.iter().find(|item| item["name"] == tool.name())?;
                        let mut schema = tool.schema();
                        if tool == Tool::InventoryPeriodSummary
                            && let Some(visible) = item["_meta"]["inventoryCostVisible"].as_bool()
                        {
                            schema["_meta"] = json!({"inventoryCostVisible":visible});
                        }
                        Some(schema)
                    })
                    .collect())
            }))
            .await;
        let mut items = Vec::new();
        let mut incomplete = false;
        for result in results {
            match result {
                Ok(available) => items.extend(available),
                Err(Error::Forbidden | Error::Hidden) => {}
                Err(_) => incomplete = true,
            }
        }
        Ok(json!({"tools":items, "_meta":{"permissionsIncomplete":incomplete}}))
    }

    async fn forward(
        &self,
        user: Principal,
        tool: Tool,
        args: &Value,
        retry: bool,
    ) -> Result<Value, Error> {
        let scopes = tool
            .delegated_scopes(&user.scopes)
            .ok_or(Error::Forbidden)?;
        let source = self
            .sources
            .get(tool.source())
            .ok_or(Error::SourceMissing)?;
        let _permit = if tool.reads_organization() {
            tokio::time::timeout(
                Duration::from_millis(500),
                source.membership_slots.acquire(),
            )
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?
        } else {
            source.slots.try_acquire().map_err(|_| Error::Unavailable)?
        };
        let grant = account_delegation_client::GrantContext {
            grant_id: user.grant,
            subject: user.subject,
            org_id: user.org,
        };
        let attempts = if retry { 2 } else { 1 };
        for attempt in 0..attempts {
            let ticket = self
                .delegation
                .ticket(grant, &user.token, tool.audience(), &scopes)
                .await
                .map_err(exchange_error)?;
            let result = mcp(
                &self.client,
                &source.url,
                ticket.bearer(),
                user.org,
                tool,
                args,
                async { Ok(()) },
            )
            .await;
            if matches!(result, Err(Error::Unauthorized)) {
                self.delegation.discard(&ticket);
                if attempt + 1 < attempts {
                    continue;
                }
            }
            return result;
        }
        Err(Error::Unauthorized)
    }
}

async fn mcp(
    client: &Client,
    url: &Url,
    token: &str,
    org: Uuid,
    tool: Tool,
    args: &Value,
    authorize_send: impl Future<Output = Result<(), Error>> + Send,
) -> Result<Value, Error> {
    let reply = mcp_request(
        client,
        url,
        token,
        org,
        json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":tool.name(),"arguments":args},
        }),
        authorize_send,
    )
    .await?;
    if reply["isError"] == true {
        return Err(Error::Unavailable);
    }
    reply["structuredContent"]
        .is_object()
        .then(|| reply["structuredContent"].clone())
        .ok_or(Error::Unavailable)
}

fn list_request() -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
}

async fn mcp_request(
    client: &Client,
    url: &Url,
    token: &str,
    org: Uuid,
    message: Value,
    authorize_send: impl Future<Output = Result<(), Error>> + Send,
) -> Result<Value, Error> {
    let base = || {
        client
            .post(url.clone())
            .bearer_auth(token)
            .header("X-Org-Id", org.to_string())
            .header("Accept", "application/json, text/event-stream")
            .timeout(Duration::from_secs(7))
    };
    let response = base().json(&json!({
        "jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":VERSION,"capabilities":{},"clientInfo":{"name":"psi-agent","version":"0.1.0"}
        }
    })).send().await.map_err(|_| Error::Unavailable)?;
    let session = response.headers().get("mcp-session-id").cloned();
    let reply = response_json(response, 1).await?;
    let version = reply["protocolVersion"]
        .as_str()
        .filter(|v| matches!(*v, VERSION | "2025-06-18" | "2025-03-26"))
        .ok_or(Error::Unavailable)?;
    let next = || {
        let request = base().header("MCP-Protocol-Version", version);
        if let Some(session) = &session {
            request.header("MCP-Session-Id", session)
        } else {
            request
        }
    };
    let initialized = next()
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .map_err(|_| Error::Unavailable)?;
    check_status(initialized.status())?;
    let result = async {
        let request = next()
            .json(&message)
            .build()
            .map_err(|_| Error::Unavailable)?;
        authorize_send.await?;
        let response = client
            .execute(request)
            .await
            .map_err(|_| Error::Unavailable)?;
        response_json(response, 2).await
    }
    .await;
    if let Some(session) = session {
        let _ = client
            .delete(url.clone())
            .bearer_auth(token)
            .header("X-Org-Id", org.to_string())
            .header("MCP-Protocol-Version", version)
            .header("MCP-Session-Id", session)
            .timeout(Duration::from_millis(300))
            .send()
            .await;
    }
    result
}

fn check_status(status: StatusCode) -> Result<(), Error> {
    match status.as_u16() {
        200..=299 => Ok(()),
        401 => Err(Error::Unauthorized),
        403 => Err(Error::Forbidden),
        404 => Err(Error::Hidden),
        410 => Err(Error::Gone("SNAPSHOT_EXPIRED")),
        _ => Err(Error::Unavailable),
    }
}

async fn response_json(response: reqwest::Response, id: u32) -> Result<Value, Error> {
    check_status(response.status())?;
    let streaming = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|content| content.starts_with("text/event-stream"));
    let message = if streaming {
        sse_reply(response, id).await?
    } else {
        json_body(response, MAX_RESPONSE)
            .await
            .map_err(|_| Error::Unavailable)?
    };
    if message["id"] != id || message["jsonrpc"] != "2.0" {
        return Err(Error::Unavailable);
    }
    if let Some(result) = message.get("result") {
        return Ok(result.clone());
    }
    Err(message["error"]["message"]
        .as_str()
        .and_then(Error::from_source_code)
        .unwrap_or(Error::Unavailable))
}

async fn sse_reply(mut response: reqwest::Response, id: u32) -> Result<Value, Error> {
    let mut buffer = Vec::new();
    let mut frame = Vec::new();
    let mut scanned = 0;
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
        if chunk.len() > MAX_RESPONSE - total {
            return Err(Error::Unavailable);
        }
        total += chunk.len();
        buffer.extend_from_slice(&chunk);
        let mut consumed = 0;
        for (index, byte) in buffer.iter().enumerate().skip(scanned) {
            if *byte != b'\n' {
                continue;
            }
            let line = &buffer[consumed..index];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            consumed = index + 1;
            if line.is_empty() {
                if frame.is_empty() {
                    continue;
                }
                let message: Value =
                    serde_json::from_slice(&frame).map_err(|_| Error::Unavailable)?;
                frame.clear();
                if message["id"] == id {
                    return Ok(message);
                }
            } else if let Some(field) = line.strip_prefix(b"data:") {
                if !frame.is_empty() {
                    frame.push(b'\n');
                }
                frame.extend_from_slice(field.strip_prefix(b" ").unwrap_or(field));
            }
        }
        buffer.drain(..consumed);
        scanned = buffer.len();
    }
    Err(Error::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Path;
    use std::sync::Mutex;

    #[tokio::test]
    async fn sse_reply_handles_fragmented_events_and_rejects_oversized_or_incomplete_responses() {
        let app = Router::new().route(
            "/{scenario}",
            get(|Path(scenario): Path<String>| async move {
                let chunks = match scenario.as_str() {
                    "fragmented" => vec![
                        b": keepalive\r\n\r\nda".to_vec(),
                        b"ta: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":2,\"result\":{}}\r".to_vec(),
                        b"\n\r\n".to_vec(),
                    ],
                    "incomplete" => {
                        vec![b"data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}".to_vec()]
                    }
                    _ => vec![vec![b' '; MAX_RESPONSE], b"\n".to_vec()],
                };
                let stream = async_stream::stream! {
                    for chunk in chunks {
                        yield Ok::<_, std::convert::Infallible>(chunk);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                (
                    [("content-type", "text/event-stream")],
                    axum::body::Body::from_stream(stream),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::transport::client_builder().build().unwrap();
        for scenario in ["fragmented", "incomplete", "oversized"] {
            let response = client
                .get(format!("http://{address}/{scenario}"))
                .send()
                .await
                .unwrap();
            match scenario {
                "fragmented" => assert_eq!(response_json(response, 2).await.unwrap(), json!({})),
                _ => assert!(matches!(
                    response_json(response, 2).await,
                    Err(Error::Unavailable)
                )),
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn authorization_runs_after_the_handshake_and_before_the_tool_request() {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/{scenario}",
                post(
                    |Path(scenario): Path<String>,
                     State(observed): State<Arc<Mutex<Vec<String>>>>,
                     Json(request): Json<Value>| async move {
                        let method = request["method"].as_str().unwrap();
                        observed.lock().unwrap().push(method.to_owned());
                        match method {
                            "initialize" => Json(json!({"jsonrpc":"2.0","id":1,
                                "result":{"protocolVersion":VERSION}}))
                            .into_response(),
                            "notifications/initialized" if scenario == "offline" => {
                                StatusCode::SERVICE_UNAVAILABLE.into_response()
                            }
                            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                            "tools/call" => Json(json!({"jsonrpc":"2.0","id":2,
                                "result":{"structuredContent":{}}}))
                            .into_response(),
                            _ => StatusCode::BAD_REQUEST.into_response(),
                        }
                    },
                ),
            )
            .with_state(observed.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::transport::client_builder().build().unwrap();
        for scenario in ["offline", "exhausted", "ok"] {
            observed.lock().unwrap().clear();
            let url = Url::parse(&format!("http://{address}/{scenario}")).unwrap();
            let result = mcp(
                &client,
                &url,
                "fixture",
                Uuid::nil(),
                Tool::AccountSelfStatus,
                &json!({}),
                async {
                    observed.lock().unwrap().push("authorize".into());
                    if scenario == "exhausted" {
                        Err(Error::Budget)
                    } else {
                        Ok(())
                    }
                },
            )
            .await;
            let mut expected = vec!["initialize", "notifications/initialized"];
            match scenario {
                "offline" => assert!(matches!(result, Err(Error::Unavailable))),
                "exhausted" => {
                    expected.push("authorize");
                    assert!(matches!(result, Err(Error::Budget)));
                }
                _ => {
                    expected.extend(["authorize", "tools/call"]);
                    assert!(result.is_ok());
                }
            }
            assert_eq!(*observed.lock().unwrap(), expected);
        }
        server.abort();
    }
}
