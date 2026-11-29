mod member;
mod tools;
mod transport;
pub use transport::Listener;

use super::{App, Error, Page, lot, purchase::OrderKind};
use axum::{
    extract::{Request, State},
    http::{header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use psi_application::{
    command::Command,
    members::{self, Member},
    report,
};
use psi_grpc::{AuthError, User};
use rmcp::{
    ErrorData as McpError, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
struct Mcp(App);

#[derive(Clone)]
struct Credential {
    user: User,
    org: Uuid,
    scopes: Vec<String>,
    token: Arc<str>,
}

impl Credential {
    async fn check(app: &App, token: Arc<str>) -> Result<Self, Error> {
        let (user, org, scopes) = app.accounts.delegated(&token).await.map_err(|e| match e {
            AuthError::Invalid => Error::Unauthenticated,
            AuthError::Unavailable => Error::Unavailable,
        })?;
        Ok(Self {
            user,
            org,
            scopes,
            token,
        })
    }
    async fn actor(&self, app: &App) -> Result<Member, Error> {
        let mut db = app.db.acquire().await?;
        Ok(members::actor(&mut db, self.org, &self.user.iss, self.user.sub, false).await?)
    }
}

async fn require_ticket(State(Mcp(app)): State<Mcp>, mut req: Request, next: Next) -> Response {
    if !app.clock.healthy() {
        return Error::ClockUntrusted.into_response();
    }
    if req.headers().contains_key(header::ORIGIN) {
        return Error::Denied.into_response();
    }
    let Some(token) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return Error::Unauthenticated.into_response();
    };
    let cred = match Credential::check(&app, token.into()).await {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    req.extensions_mut().insert(cred);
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
        .and_then(|p| p.extensions.get::<Credential>())
        .ok_or_else(|| mcp_error(Error::Unauthenticated))
}
fn mcp_error(err: Error) -> McpError {
    let (status, code, description) = err.details();
    if status.is_server_error() {
        McpError::internal_error(code, None)
    } else {
        McpError::invalid_params(code, Some(json!({"detail":description})))
    }
}
impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new("psi-server", env!("CARGO_PKG_VERSION")))
    }
    async fn list_tools(
        &self,
        page: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        if page.is_some_and(|p| p.cursor.is_some()) {
            return Err(mcp_error(Error::Invalid));
        }
        let cred = credential(&ctx)?;
        let actor = cred.actor(&self.0).await.map_err(mcp_error)?;
        Ok(ListToolsResult::with_all_items(
            tools::ALL
                .iter()
                .filter(|t| t.allowed(cred, &actor))
                .filter(|t| {
                    !matches!(
                        t.name,
                        "inventory_period_summary"
                            | "inventory_evidence_page"
                            | "inventory_loss_ranking"
                            | "lot_trace"
                    ) || !actor.warehouse_ids.is_empty()
                })
                .map(|t| {
                    let mut schema = t.schema();
                    if t.name == "inventory_period_summary" {
                        schema.meta =
                            Some(rmcp::model::MetaObject(serde_json::Map::from_iter([(
                                "inventoryCostVisible".into(),
                                json!(actor.cost_access),
                            )])));
                    }
                    schema
                })
                .collect(),
        ))
    }
    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let cred = credential(&ctx)?;
        let tool = tools::ALL
            .iter()
            .find(|t| t.name == req.name.as_ref())
            .ok_or_else(|| mcp_error(Error::Invalid))?;
        let actor = cred.actor(&self.0).await.map_err(mcp_error)?;
        if !tool.allowed(cred, &actor) {
            return Err(mcp_error(Error::Denied));
        }
        let mut data = tool
            .execute(&self.0, cred, &actor, req.arguments.unwrap_or_default())
            .await
            .map_err(mcp_error)?;
        let current = Credential::check(&self.0, cred.token.clone())
            .await
            .map_err(mcp_error)?;
        if current.org != cred.org
            || current.user.sub != cred.user.sub
            || current.user.iss != cred.user.iss
        {
            return Err(mcp_error(Error::Denied));
        }
        let after = current.actor(&self.0).await.map_err(mcp_error)?;
        if !tool.allowed(&current, &after)
            || after.member_id != actor.member_id
            || after.version != actor.version
            || after.cost_access != actor.cost_access
            || after.warehouse_ids != actor.warehouse_ids
            || after.direct_capabilities != actor.direct_capabilities
            || after.roles != actor.roles
        {
            return Err(mcp_error(Error::Denied));
        }
        let object = data
            .as_object_mut()
            .ok_or_else(|| mcp_error(Error::State))?;
        object.insert("source".into(), json!("psi-server"));
        object
            .entry("read_at")
            .or_insert_with(|| json!(chrono::Utc::now()));
        object
            .entry("coverage")
            .or_insert_with(|| json!("complete"));
        Ok(CallToolResult::structured(data).into())
    }
}
