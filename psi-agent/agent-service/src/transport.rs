use crate::setting;
use anyhow::{Context, Result, ensure};
use axum::{Json, Router, http::StatusCode};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{future, io::Cursor, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

pub struct Tls {
    ca: Vec<u8>,
    cert: Vec<u8>,
    key: Vec<u8>,
}

pub struct TlsListener {
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

pub async fn serve_probes(router: Router) -> Result<()> {
    let Ok(bind) = setting("AGENT_PROBE_BIND") else {
        return future::pending().await;
    };
    let bind: SocketAddr = bind.parse()?;
    ensure!(
        bind.ip().is_loopback(),
        "AGENT_PROBE_BIND must use a loopback address"
    );
    let listener = TcpListener::bind(bind).await?;
    Ok(axum::serve(listener, router).await?)
}

pub fn readiness(ready: bool) -> (StatusCode, Json<Value>) {
    if ready {
        (StatusCode::OK, Json(json!({"status":"ready"})))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status":"not_ready"})),
        )
    }
}

pub fn https(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "expected a fixed HTTPS endpoint"
    );
    Ok(url)
}

pub fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
}

impl Tls {
    pub fn load() -> Result<Self> {
        Ok(Self {
            ca: std::fs::read(setting("AGENT_MTLS_CA")?)?,
            cert: std::fs::read(setting("AGENT_MTLS_CERT")?)?,
            key: std::fs::read(setting("AGENT_MTLS_KEY")?)?,
        })
    }

    pub fn account(&self) -> Result<Channel> {
        Ok(self.account_endpoint()?.connect_lazy())
    }

    pub fn account_endpoint(&self) -> Result<Endpoint> {
        let address = setting("AGENT_ACCOUNT_GRPC")?;
        https(&address)?;
        Ok(Endpoint::from_shared(address)?
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .tls_config(
                ClientTlsConfig::new()
                    .ca_certificate(Certificate::from_pem(&self.ca))
                    .identity(Identity::from_pem(&self.cert, &self.key)),
            )?)
    }

    pub fn http(&self) -> Result<Client> {
        let mut pem = self.cert.clone();
        pem.push(b'\n');
        pem.extend(&self.key);
        let ca = reqwest::Certificate::from_pem(&self.ca)?;
        Ok(client_builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(ca)
            .identity(reqwest::Identity::from_pem(&pem)?)
            .timeout(Duration::from_secs(12))
            .build()?)
    }

    pub async fn bind(&self, bind: &str) -> Result<TlsListener> {
        let mut roots = rustls::RootCertStore::empty();
        for ca in rustls_pemfile::certs(&mut Cursor::new(&self.ca)) {
            roots.add(ca?)?;
        }
        let server_cert = std::env::var_os("AGENT_MTLS_SERVER_CERT")
            .map(std::fs::read)
            .transpose()?;
        let server_key = std::env::var_os("AGENT_MTLS_SERVER_KEY")
            .map(std::fs::read)
            .transpose()?;
        ensure!(
            server_cert.is_some() == server_key.is_some(),
            "configure both internal server TLS files"
        );
        let cert =
            rustls_pemfile::certs(&mut Cursor::new(server_cert.as_ref().unwrap_or(&self.cert)))
                .collect::<Result<Vec<_>, _>>()?;
        let key = rustls_pemfile::private_key(&mut Cursor::new(
            server_key.as_ref().unwrap_or(&self.key),
        ))?
        .context("missing TLS key")?;
        let mut config = rustls::ServerConfig::builder()
            .with_client_cert_verifier(
                rustls::server::WebPkiClientVerifier::builder(Arc::new(roots)).build()?,
            )
            .with_single_cert(cert, key)?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(TlsListener {
            listener: TcpListener::bind(bind).await?,
            acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        })
    }
}

impl TlsListener {
    pub async fn serve(self, peer: &str, router: Router) -> Result<()> {
        let identity = format!("spiffe://psi.local/{peer}");
        let capacity = Arc::new(Semaphore::new(128));
        loop {
            let (socket, _) = self.listener.accept().await?;
            let Ok(permit) = capacity.clone().try_acquire_owned() else {
                continue;
            };
            let acceptor = self.acceptor.clone();
            let service = TowerToHyperService::new(router.clone());
            let identity = identity.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(stream)) =
                    tokio::time::timeout(Duration::from_secs(5), acceptor.accept(socket)).await
                else {
                    return;
                };
                let leaf = stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|chain| chain.first());
                if leaf.is_some_and(|leaf| matches_identity(leaf.as_ref(), &identity)) {
                    let _ = Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                }
            });
        }
    }
}

fn matches_identity(der: &[u8], identity: &str) -> bool {
    let Ok((_, cert)) = parse_x509_certificate(der) else {
        return false;
    };
    let Ok(Some(san)) = cert.subject_alternative_name() else {
        return false;
    };
    let mut identities = san.value.general_names.iter().filter_map(|name| {
        if let GeneralName::URI(uri) = name {
            Some(*uri)
        } else {
            None
        }
    });
    identities.next() == Some(identity) && identities.next().is_none()
}

pub async fn json_body(mut response: reqwest::Response, max: usize) -> Result<serde_json::Value> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= max - data.len(), "response too large");
        data.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&data)?)
}
