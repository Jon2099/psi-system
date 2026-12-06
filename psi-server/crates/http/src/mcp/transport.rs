use super::{App, Mcp, require_ticket};
use axum::{Router, middleware};
use psi_mcp_transport::{GATEWAY_IDENTITY, streamable_http};
use std::net::SocketAddr;

pub struct Listener {
    pub address: SocketAddr,
    pub ca: Vec<u8>,
    pub certificate: Vec<u8>,
    pub key: Vec<u8>,
    pub allowed_hosts: Vec<String>,
}
impl Listener {
    pub async fn serve(
        self,
        db: sqlx::PgPool,
        accounts: psi_grpc::Accounts,
        cursor_key: Vec<u8>,
        clock: psi_clock::Clock,
        shutdown: impl std::future::Future<Output = ()>,
    ) -> anyhow::Result<()> {
        let app = App::new(db, accounts, cursor_key, clock)?;
        let state = Mcp(app);
        let service = streamable_http(state.clone(), "psi", self.allowed_hosts);
        let routes = Router::new()
            .route_service("/mcp", service)
            .layer(middleware::from_fn_with_state(state, require_ticket));
        psi_mcp_transport::Listener {
            address: self.address,
            ca: &self.ca,
            certificate: &self.certificate,
            key: &self.key,
            expected_peer: GATEWAY_IDENTITY,
        }
        .serve(routes, shutdown)
        .await
    }
}
