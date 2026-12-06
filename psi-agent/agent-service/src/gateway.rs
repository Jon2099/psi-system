use crate::{
    auth::{Accounts, Principal, one},
    business::Tool,
    error::Error,
    setting,
    tool_client::{VERSION, exchange_error, list_request, mcp, mcp_request},
    transport::{Tls, https, readiness, serve_probes},
};
use account_delegation_client::DelegationClient;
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
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;
use tonic::transport::Endpoint;
use uuid::Uuid;

const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
const SOURCE_SETTINGS: [(&str, &str); 4] = [
    ("psi-server", "AGENT_PSI_MCP_URL"),
    ("finance-server", "AGENT_FINANCE_MCP_URL"),
    ("account-server", "AGENT_ACCOUNT_MCP_URL"),
    ("payment-server", "AGENT_PAYMENT_MCP_URL"),
];

struct Source {
    url: Url,
    slots: Semaphore,
    membership_slots: Semaphore,
    schema_drift: Mutex<HashMap<&'static str, RequiredDrift>>,
}

#[derive(Debug, PartialEq, Eq)]
struct RequiredDrift {
    source_only: Vec<String>,
    local_only: Vec<String>,
}

fn required_drift(local: &Value, remote: &Value) -> RequiredDrift {
    fn required(schema: &Value) -> BTreeSet<&str> {
        schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    }
    let local = required(local);
    let source = required(remote);
    RequiredDrift {
        source_only: source
            .difference(&local)
            .map(|field| (*field).to_owned())
            .collect(),
        local_only: local
            .difference(&source)
            .map(|field| (*field).to_owned())
            .collect(),
    }
}

impl Source {
    fn check_required(&self, tool: Tool, local: &Value, remote: &Value) {
        let drift = required_drift(local, remote);
        let mut observed = self.schema_drift.lock().unwrap();
        if drift.source_only.is_empty() && drift.local_only.is_empty() {
            observed.remove(tool.name());
        } else if observed.get(tool.name()) != Some(&drift) {
            tracing::warn!(
                source=tool.source(), tool=tool.name(),
                source_only=drift.source_only.len(), local_only=?drift.local_only,
                "MCP required arguments differ from the Agent tool contract"
            );
            observed.insert(tool.name(), drift);
        }
    }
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
                    schema_drift: Mutex::new(HashMap::new()),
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
                        source.check_required(tool, &schema["inputSchema"], &item["inputSchema"]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_arguments_are_compared_as_sets() {
        let local = json!({"required":["sku_id","org_id"]});
        assert_eq!(
            required_drift(&local, &json!({"required":["org_id","sku_id"]})),
            RequiredDrift {
                source_only: vec![],
                local_only: vec![]
            }
        );
        assert_eq!(
            required_drift(&local, &json!({"required":["org_id","warehouse_id"]})),
            RequiredDrift {
                source_only: vec!["warehouse_id".into()],
                local_only: vec!["sku_id".into()]
            }
        );
    }
}
