use crate::{App, Failure, delegation, shutdown, token};
use account_identity::is_token;
use anyhow::{Context, Result};
use std::{env, fs, net::SocketAddr, sync::Arc, time::Duration};
use tonic::{
    Request, Response, Status,
    transport::{Certificate, ClientTlsConfig, Identity, Server, ServerTlsConfig},
};
use uuid::Uuid;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

pub mod rpc {
    tonic::include_proto!("account.v1");
}
pub mod directory {
    tonic::include_proto!("directory.v1");
}

pub struct Config {
    grpc: SocketAddr,
    pub mcp: SocketAddr,
    pub server_cert: Vec<u8>,
    pub server_key: Vec<u8>,
    pub ca: Vec<u8>,
    pub prefix: String,
    pub directories: crate::mcp::Directories,
}

impl Config {
    pub fn load() -> Result<Option<Arc<Self>>> {
        let Ok(address) = env::var("ACCOUNT_GRPC_BIND") else {
            return Ok(None);
        };
        let ca = fs::read(env::var("ACCOUNT_MTLS_CA")?).context("read workload CA")?;
        let prefix = crate::env_default("ACCOUNT_WORKLOAD_PREFIX", "spiffe://psi.local/");
        let uri = url::Url::parse(&prefix)?;
        anyhow::ensure!(
            uri.scheme() == "spiffe"
                && uri.host().is_some()
                && prefix.ends_with('/')
                && uri.query().is_none()
                && uri.fragment().is_none(),
            "invalid workload identity prefix"
        );
        let directories = crate::mcp::Directories::load(&ca)?;
        Ok(Some(Arc::new(Self {
            grpc: address.parse()?,
            mcp: crate::env_default("ACCOUNT_MCP_BIND", "127.0.0.1:9443").parse()?,
            server_cert: fs::read(env::var("ACCOUNT_MTLS_CERT")?)
                .context("read server certificate")?,
            server_key: fs::read(env::var("ACCOUNT_MTLS_KEY")?).context("read server key")?,
            ca,
            prefix,
            directories,
        })))
    }
}

pub fn peer_name(der: &[u8], prefix: &str) -> Option<&'static str> {
    let (_, certificate) = parse_x509_certificate(der).ok()?;
    let san = certificate.subject_alternative_name().ok()??;
    let mut uris = san
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    let identity = uris.next()?.strip_prefix(prefix)?;
    if uris.next().is_some() {
        return None;
    }
    [
        "psi-server",
        "finance-server",
        "payment-server",
        "account-server",
        "agent-api",
        delegation::WORKER,
        delegation::GATEWAY,
    ]
    .into_iter()
    .find(|candidate| *candidate == identity)
}

pub fn db_status(error: sqlx::Error) -> Status {
    failure_status(error.into())
}

pub fn failure_status(_: Failure) -> Status {
    Status::unavailable("IDENTITY_UNAVAILABLE")
}

#[derive(Clone)]
struct Service {
    exchanges: Arc<tokio::sync::Semaphore>,
    app: App,
    config: Arc<Config>,
}

impl Service {
    async fn exchange_for(
        &self,
        actor: &str,
        body: rpc::ExchangeRequest,
        admission: Option<(&str, &rpc::AdmissionOperation)>,
    ) -> Result<Response<rpc::ExchangeResponse>, Status> {
        if body.client_id.is_empty()
            || body.subject_token.is_empty()
            || body.audience.is_empty()
            || body.scopes.is_empty()
        {
            return Err(Status::invalid_argument("MISSING_EXCHANGE_PARAMETERS"));
        }
        if actor != body.client_id {
            return Err(Status::unauthenticated("WORKLOAD_CLIENT_MISMATCH"));
        }
        let _permit = self.exchanges.try_acquire().map_err(|_| {
            tracing::debug!("account exchange capacity reached");
            Status::unavailable("EXCHANGE_BUSY")
        })?;
        let (access_token, expires_in, scopes) = delegation::exchange(
            &self.app,
            actor,
            &body.subject_token,
            &body.audience,
            &body.scopes,
            admission,
        )
        .await?;
        Ok(Response::new(rpc::ExchangeResponse {
            access_token,
            expires_in,
            scopes,
            token_type: "Bearer".into(),
            issued_token_type: "urn:ietf:params:oauth:token-type:access_token".into(),
        }))
    }

    fn caller<T>(&self, request: &Request<T>) -> Result<&'static str, Status> {
        let certs = request
            .peer_certs()
            .ok_or_else(|| Status::unauthenticated("mTLS required"))?;
        let leaf = certs
            .first()
            .ok_or_else(|| Status::unauthenticated("mTLS required"))?;
        peer_name(leaf.as_ref(), &self.config.prefix)
            .ok_or_else(|| Status::permission_denied("WORKLOAD_NOT_REGISTERED"))
    }
}

fn audiences(caller: &str) -> &'static [&'static str] {
    match caller {
        "psi-server" => &["psi-api", "psi-mcp"],
        "finance-server" => &["finance-api", "finance-mcp"],
        "payment-server" => &["payment-mcp"],
        "account-server" => &["account-mcp"],
        "agent-api" => &["agent-api"],
        delegation::GATEWAY => &[delegation::FIRST_TARGET],
        _ => &[],
    }
}

#[tonic::async_trait]
impl rpc::token_service_server::TokenService for Service {
    async fn authorize_organization_admin(
        &self,
        request: Request<rpc::AuthorizeOrganizationAdminRequest>,
    ) -> Result<Response<rpc::AuthorizeOrganizationAdminResponse>, Status> {
        if self.caller(&request)? != "psi-server" {
            return Err(Status::permission_denied("METHOD_NOT_ALLOWED"));
        }
        let token = request.into_inner().token;
        if token.is_empty() || token.len() > 8192 {
            return Err(Status::unauthenticated("UNAUTHENTICATED"));
        }
        let mut db = self.app.db.acquire().await.map_err(db_status)?;
        let claims = crate::admin::authorize_token(
            &self.app,
            &mut db,
            Some(&token),
            &[crate::admin::ORGANIZATION_SCOPE],
        )
        .await
        .map_err(|error| match error.0 {
            axum::http::StatusCode::UNAUTHORIZED => Status::unauthenticated("UNAUTHENTICATED"),
            axum::http::StatusCode::FORBIDDEN => Status::permission_denied("FORBIDDEN"),
            _ => failure_status(error),
        })?;
        if claims.cnf.is_some() || claims.org_id.is_some() {
            return Err(Status::unauthenticated("UNAUTHENTICATED"));
        }
        Ok(Response::new(rpc::AuthorizeOrganizationAdminResponse {
            issuer: claims.iss,
            subject: claims.sub.to_string(),
        }))
    }

    async fn get_verification_keys(
        &self,
        request: Request<rpc::GetVerificationKeysRequest>,
    ) -> Result<Response<rpc::GetVerificationKeysResponse>, Status> {
        let caller = self.caller(&request)?;
        if audiences(caller).is_empty() {
            return Err(Status::permission_denied("METHOD_NOT_ALLOWED"));
        }
        Ok(Response::new(rpc::GetVerificationKeysResponse {
            issuer: self.app.issuer.clone(),
            jwks_json: self.app.keys.jwks().to_string(),
            max_age_seconds: 60,
        }))
    }

    async fn introspect(
        &self,
        request: Request<rpc::IntrospectRequest>,
    ) -> Result<Response<rpc::IntrospectResponse>, Status> {
        let caller = self.caller(&request)?;
        let allowed = audiences(caller);
        if allowed.is_empty() {
            return Err(Status::permission_denied("METHOD_NOT_ALLOWED"));
        }
        let plain = request.into_inner().token;
        if plain.is_empty() || plain.len() > 8192 {
            return Ok(Response::new(Default::default()));
        }
        if is_token(&plain) {
            let _permit = self
                .app
                .ticket_read_slots
                .try_acquire()
                .map_err(|_| Status::unavailable("INTROSPECTION_BUSY"))?;
            let mut db = self.app.db.acquire().await.map_err(db_status)?;
            for audience in allowed.iter().filter(|audience| audience.ends_with("-mcp")) {
                if let Some(ticket) = delegation::active(&mut db, &plain, audience)
                    .await
                    .map_err(db_status)?
                {
                    return Ok(Response::new(rpc::IntrospectResponse {
                        active: true,
                        issuer: self.app.issuer.clone(),
                        subject: ticket.subject.to_string(),
                        audience: ticket.target_aud,
                        session_id: ticket.session_id.to_string(),
                        grant_id: ticket.grant_id.to_string(),
                        scopes: ticket.scopes,
                        expires_at_unix: ticket.expires_at.timestamp(),
                        org_id: ticket.org_id.to_string(),
                        actor: ticket.actor_client,
                        client_id: String::new(),
                        token_type: "Bearer".into(),
                        cnf_jkt: None,
                    }));
                }
            }
        } else {
            for audience in allowed.iter().filter(|audience| audience.ends_with("-api")) {
                if let Some(claims) =
                    self.app
                        .keys
                        .verify_access(&plain, &self.app.issuer, audience)
                {
                    let mut db = self.app.db.acquire().await.map_err(db_status)?;
                    if token::active(&mut db, &claims)
                        .await
                        .map_err(failure_status)?
                    {
                        return Ok(Response::new(rpc::IntrospectResponse {
                            active: true,
                            issuer: claims.iss,
                            subject: claims.sub.to_string(),
                            audience: claims.aud,
                            session_id: claims.sid.to_string(),
                            grant_id: claims.grant_id.to_string(),
                            scopes: claims
                                .scope
                                .split_ascii_whitespace()
                                .map(str::to_owned)
                                .collect(),
                            expires_at_unix: claims.exp,
                            org_id: claims.org_id.map(|id| id.to_string()).unwrap_or_default(),
                            actor: String::new(),
                            client_id: claims.client_id,
                            token_type: if claims.cnf.is_some() {
                                "DPoP"
                            } else {
                                "Bearer"
                            }
                            .into(),
                            cnf_jkt: claims.cnf.map(|c| c.jkt),
                        }));
                    }
                }
            }
        }
        Ok(Response::new(Default::default()))
    }

    async fn exchange(
        &self,
        request: Request<rpc::ExchangeRequest>,
    ) -> Result<Response<rpc::ExchangeResponse>, Status> {
        let actor = self.caller(&request)?;
        let body = request.into_inner();
        self.exchange_for(actor, body, None).await
    }

    async fn exchange_verified(
        &self,
        request: Request<rpc::ExchangeVerifiedRequest>,
    ) -> Result<Response<rpc::ExchangeResponse>, Status> {
        let actor = self.caller(&request)?;
        if actor != delegation::WORKER {
            return Err(Status::permission_denied("WORKER_REQUIRED"));
        }
        let req = request.into_inner();
        let body = req
            .exchange
            .ok_or_else(|| Status::invalid_argument("exchange required"))?;
        let op = req
            .operation
            .ok_or_else(|| Status::invalid_argument("operation required"))?;
        self.exchange_for(actor, body, Some((&req.admission, &op)))
            .await
    }

    async fn revoke(
        &self,
        request: Request<rpc::RevokeRequest>,
    ) -> Result<Response<rpc::RevokeResponse>, Status> {
        let actor = self.caller(&request)?;
        if !matches!(actor, delegation::WORKER | delegation::GATEWAY) {
            return Err(Status::permission_denied("METHOD_NOT_ALLOWED"));
        }
        delegation::revoke(&self.app, actor, &request.into_inner().token).await?;
        Ok(Response::new(rpc::RevokeResponse {}))
    }
}

#[tonic::async_trait]
impl rpc::subject_directory_service_server::SubjectDirectoryService for Service {
    async fn validate_member_subject(
        &self,
        request: Request<rpc::ValidateMemberSubjectRequest>,
    ) -> Result<Response<rpc::ValidateMemberSubjectResponse>, Status> {
        let actor = self.caller(&request)?;
        if !matches!(actor, "psi-server" | "finance-server") {
            return Err(Status::permission_denied("METHOD_NOT_ALLOWED"));
        }
        let req = request.into_inner();
        let invalid = || Status::invalid_argument("INVALID_SUBJECT_REFERENCE");
        let subject = Uuid::parse_str(&req.subject).map_err(|_| invalid())?;
        let org = Uuid::parse_str(&req.org_id).map_err(|_| invalid())?;
        if !crate::client::https_uri(&req.issuer)
            || req.request_id.is_empty()
            || req.request_id.len() > 128
            || !req.request_id.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(invalid());
        }
        charge(&self.app, "member_subject", actor, 240).await?;
        let eligible = req.issuer == self.app.issuer
            && sqlx::query_scalar::<_, bool>(
                "select exists(
            select 1 from account a where a.id=$1 and a.status='active' and a.activated_at is not null
            and not exists(select 1 from account_admin p where p.account_id=a.id and p.revoked_at is null and p.authority='platform'))",
            )
            .bind(subject)
            .fetch_one(&self.app.db)
            .await
            .map_err(db_status)?;
        tracing::info!(actor,%subject,%org,request_id=%req.request_id,eligible,"member subject checked");
        Ok(Response::new(rpc::ValidateMemberSubjectResponse {
            eligible,
        }))
    }
}

pub async fn charge(app: &App, scope: &str, subject: &str, quota: i32) -> Result<(), Status> {
    let count: i32 = sqlx::query_scalar("insert into internal_rate_window(window_started_at,dimension,key_digest,attempts)
        values(date_trunc('minute',clock_timestamp()),$1,$2,1)
        on conflict(window_started_at,dimension,key_digest)
            do update set attempts=least(internal_rate_window.attempts+1,1000000) returning attempts")
        .bind(scope).bind(account_identity::digest(&app.rate_hmac,scope,&[subject]))
        .fetch_one(&app.login_db).await.map_err(db_status)?;
    if count > quota {
        return Err(Status::resource_exhausted("RATE_LIMITED"));
    }
    Ok(())
}

pub fn client_tls(ca: &[u8], cert: Vec<u8>, key: Vec<u8>) -> ClientTlsConfig {
    ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca))
        .identity(Identity::from_pem(cert, key))
}

pub async fn serve(config: Option<Arc<Config>>, app: App) -> Result<()> {
    let Some(config) = config else {
        return Ok(());
    };
    let tls = ServerTlsConfig::new()
        .identity(Identity::from_pem(&config.server_cert, &config.server_key))
        .client_ca_root(Certificate::from_pem(&config.ca));
    let grpc_address = config.grpc;
    let services = Service {
        // Each admitted call uses at most one of the 12 business-pool connections.
        exchanges: Arc::new(tokio::sync::Semaphore::new(2)),
        app: app.clone(),
        config: config.clone(),
    };
    let grpc = async move {
        tracing::info!(address=%grpc_address,"account gRPC listening");
        Server::builder()
            .tls_config(tls)?
            .timeout(Duration::from_secs(5))
            .add_service(
                rpc::token_service_server::TokenServiceServer::new(services.clone())
                    .max_decoding_message_size(16 * 1024),
            )
            .add_service(
                rpc::subject_directory_service_server::SubjectDirectoryServiceServer::new(services)
                    .max_decoding_message_size(4096),
            )
            .serve_with_shutdown(grpc_address, shutdown())
            .await?;
        Ok(())
    };
    tokio::try_join!(grpc, crate::mcp::serve(config, app))?;
    Ok(())
}
