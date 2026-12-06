use anyhow::Context;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use rmcp::{
    ServerHandler,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use std::{future::Future, io::Cursor, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
};
use tower_service::Service;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

pub const GATEWAY_IDENTITY: &str = "spiffe://psi.local/agent-gateway";

#[derive(Debug)]
pub struct InvalidCertificate;

/// Extract exactly one URI SAN from a TLS-verified leaf certificate.
pub fn workload_uri(leaf: &[u8]) -> Result<Option<&str>, InvalidCertificate> {
    let (_, cert) = parse_x509_certificate(leaf).map_err(|_| InvalidCertificate)?;
    let Some(names) = cert
        .subject_alternative_name()
        .map_err(|_| InvalidCertificate)?
    else {
        return Ok(None);
    };
    let mut uris = names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    Ok(uris.next().filter(|_| uris.next().is_none()))
}

pub fn streamable_http<H: ServerHandler + Clone>(
    handler: H,
    service_host: &str,
    extra_hosts: Vec<String>,
) -> StreamableHttpService<H, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation()
        .with_allowed_hosts(
            [service_host, "localhost", "127.0.0.1"]
                .into_iter()
                .map(str::to_owned)
                .chain(extra_hosts)
                .collect::<Vec<_>>(),
        )
        .with_max_request_body_bytes(16 * 1024);
    StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

pub struct Listener<'a> {
    pub address: SocketAddr,
    pub ca: &'a [u8],
    pub certificate: &'a [u8],
    pub key: &'a [u8],
    pub expected_peer: &'a str,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl Listener<'_> {
    pub async fn serve<S, B>(
        self,
        routes: S,
        shutdown: impl Future<Output = ()>,
    ) -> anyhow::Result<()>
    where
        S: Service<http::Request<hyper::body::Incoming>, Response = http::Response<B>>
            + Clone
            + Send
            + 'static,
        S::Future: Send + 'static,
        S::Error: Into<BoxError>,
        B: http_body::Body<Data = bytes::Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let mut roots = rustls::RootCertStore::empty();
        for ca in rustls_pemfile::certs(&mut Cursor::new(self.ca)) {
            roots.add(ca?)?;
        }
        let chain = rustls_pemfile::certs(&mut Cursor::new(self.certificate))
            .collect::<Result<Vec<_>, _>>()?;
        let key = rustls_pemfile::private_key(&mut Cursor::new(self.key))?
            .context("missing MCP private key")?;
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
        let mut tls = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind(self.address).await?;
        let expected_peer = Arc::<str>::from(self.expected_peer);
        let capacity = Arc::new(Semaphore::new(128));
        let (stop, _) = watch::channel(());
        let mut tasks = JoinSet::new();
        tokio::pin!(shutdown);
        let result = loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break Ok(()),
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                result = listener.accept() => {
                    let (stream, _) = match result {
                        Ok(connection) => connection,
                        Err(error) => break Err(error.into()),
                    };
                    let Ok(permit) = capacity.clone().try_acquire_owned() else { continue };
                    let acceptor = acceptor.clone();
                    let service = TowerToHyperService::new(routes.clone());
                    let expected_peer = expected_peer.clone();
                    let mut stop = stop.subscribe();
                    tasks.spawn(async move {
                        let _permit = permit;
                        let handshake = tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream));
                        let Ok(Ok(stream)) = (tokio::select! {
                            biased;
                            _ = stop.changed() => return,
                            result = handshake => result,
                        }) else { return };
                        let peer = stream.get_ref().1.peer_certificates()
                            .and_then(|chain| chain.first())
                            .and_then(|leaf| workload_uri(leaf.as_ref()).ok().flatten());
                        if peer != Some(expected_peer.as_ref()) {
                            return;
                        }
                        let builder = Builder::new(TokioExecutor::new());
                        let connection = builder.serve_connection(TokioIo::new(stream), service);
                        tokio::pin!(connection);
                        tokio::select! {
                            biased;
                            _ = stop.changed() => {
                                connection.as_mut().graceful_shutdown();
                                let _ = connection.await;
                            }
                            _ = &mut connection => {}
                        }
                    });
                }
            }
        };
        drop(listener);
        stop.send_replace(());
        if tokio::time::timeout(Duration::from_secs(20), async {
            while tasks.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            tasks.shutdown().await;
        }
        result
    }
}
