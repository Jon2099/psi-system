use super::{App, Mcp, require_ticket};
use anyhow::Context;
use axum::{Router, middleware};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::{io::Cursor, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};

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
        let Self {
            address,
            ca,
            certificate,
            key,
            mut allowed_hosts,
        } = self;
        tokio::pin!(shutdown);

        let mut roots = rustls::RootCertStore::empty();
        for ca in rustls_pemfile::certs(&mut Cursor::new(ca)) {
            roots.add(ca?)?;
        }
        let chain =
            rustls_pemfile::certs(&mut Cursor::new(certificate)).collect::<Result<Vec<_>, _>>()?;
        let key = rustls_pemfile::private_key(&mut Cursor::new(key))?
            .context("missing MCP private key")?;
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
        let mut tls = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        allowed_hosts.extend(["psi".into(), "localhost".into(), "127.0.0.1".into()]);
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .enforce_origin_validation()
            .with_allowed_hosts(allowed_hosts)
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
                _ = &mut shutdown => return Ok(()),
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                result = listener.accept() => {
                    let (stream, _) = result?;
                    let Ok(permit) = capacity.clone().try_acquire_owned() else { continue };
                    let acceptor = acceptor.clone();
                    let service = TowerToHyperService::new(routes.clone());
                    tasks.spawn(async move {
                        let _permit = permit;
                        let handshake = tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream));
                        let Ok(Ok(stream)) = handshake.await else { return };
                        let gateway = stream.get_ref().1.peer_certificates().and_then(|chain| chain.first())
                            .is_some_and(|leaf| psi_grpc::workload_identity_matches(leaf, "spiffe://psi.local/agent-gateway"));
                        if gateway {
                            let _ = Builder::new(TokioExecutor::new())
                                .serve_connection(TokioIo::new(stream), service).await;
                        }
                    });
                }
            }
        }
    }
}
