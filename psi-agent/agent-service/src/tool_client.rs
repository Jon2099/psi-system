use crate::{auth::Credential, business::Tool, error::Error, transport::json_body};
use account_delegation_client::{AdmissionOperation, DelegationClient};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::{collections::BTreeSet, future::Future, sync::Arc, time::Duration};
use uuid::Uuid;

pub(crate) const VERSION: &str = "2025-11-25";
const MAX_RESPONSE: usize = 1_048_576;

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

pub(crate) fn exchange_error(status: tonic::Status) -> Error {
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

pub(crate) async fn mcp(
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

pub(crate) fn list_request() -> Value {
    json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
}

pub(crate) async fn mcp_request(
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
    use axum::{
        Json, Router,
        extract::{Path, State},
        response::IntoResponse,
        routing::{get, post},
    };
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
