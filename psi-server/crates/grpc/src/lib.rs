pub mod dead_letter;
pub mod ops {
    tonic::include_proto!("ops.v1");
}
use anyhow::{Result, ensure};
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use uuid::Uuid;

mod rpc {
    tonic::include_proto!("account.v1");
}
use rpc::token_service_client::TokenServiceClient;

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub iss: String,
    pub sub: Uuid,
    pub org_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct AccessClaims {
    #[serde(flatten)]
    user: User,
    aud: String,
    exp: i64,
    iat: i64,
}

#[derive(Debug)]
pub enum AuthError {
    Invalid,
    Unavailable,
}

struct CachedKeys {
    keys: JwkSet,
    expires: Instant,
    fetched: Instant,
}

#[derive(Clone)]
pub struct Accounts {
    client: TokenServiceClient<Channel>,
    issuer: String,
    directory: rpc::subject_directory_service_client::SubjectDirectoryServiceClient<Channel>,
    cache: Arc<Mutex<Option<CachedKeys>>>,
}

impl Accounts {
    pub fn connect(
        endpoint: String,
        issuer: String,
        ca: Vec<u8>,
        cert: Vec<u8>,
        key: Vec<u8>,
    ) -> Result<Self> {
        ensure!(!issuer.is_empty(), "account issuer is required");
        let channel = workload_channel(endpoint, ca, cert, key)?;
        Ok(Self {
            client: TokenServiceClient::new(channel.clone()),
            directory: rpc::subject_directory_service_client::SubjectDirectoryServiceClient::new(
                channel,
            ),
            issuer,
            cache: Default::default(),
        })
    }

    pub async fn organization_admin(&self, token: &str) -> Result<Option<User>, AuthError> {
        if token.is_empty() || token.len() > 8192 {
            return Err(AuthError::Invalid);
        }
        let response = match self
            .client
            .clone()
            .authorize_organization_admin(rpc::AuthorizeOrganizationAdminRequest {
                token: token.into(),
            })
            .await
        {
            Ok(response) => response.into_inner(),
            Err(status) if status.code() == tonic::Code::PermissionDenied => return Ok(None),
            Err(status) if status.code() == tonic::Code::Unauthenticated => {
                return Err(AuthError::Invalid);
            }
            Err(_) => return Err(AuthError::Unavailable),
        };
        if response.issuer != self.issuer {
            return Err(AuthError::Invalid);
        }
        let sub = Uuid::parse_str(&response.subject)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or(AuthError::Invalid)?;
        Ok(Some(User {
            iss: response.issuer,
            sub,
            org_id: None,
        }))
    }

    pub async fn eligible_member(
        &self,
        issuer: &str,
        subject: Uuid,
        org: Uuid,
        request_id: &str,
    ) -> Result<bool, AuthError> {
        if issuer != self.issuer {
            return Ok(false);
        }
        let request = rpc::ValidateMemberSubjectRequest {
            issuer: issuer.into(),
            subject: subject.to_string(),
            org_id: org.to_string(),
            request_id: request_id.into(),
        };
        Ok(self
            .directory
            .clone()
            .validate_member_subject(request)
            .await
            .map_err(|_| AuthError::Unavailable)?
            .into_inner()
            .eligible)
    }

    pub async fn delegated(&self, token: &str) -> Result<(User, Uuid, Vec<String>), AuthError> {
        if token.is_empty() || token.len() > 8192 {
            return Err(AuthError::Invalid);
        }
        let ticket = self
            .client
            .clone()
            .introspect(rpc::IntrospectRequest {
                token: token.into(),
            })
            .await
            .map_err(|_| AuthError::Unavailable)?
            .into_inner();
        if !ticket.active
            || ticket.issuer != self.issuer
            || ticket.audience != "psi-mcp"
            || ticket.actor != "agent-gateway"
            || ticket.token_type != "Bearer"
            || ticket.expires_at_unix <= Utc::now().timestamp()
        {
            return Err(AuthError::Invalid);
        }
        let id = |value: &str| {
            Uuid::parse_str(value)
                .ok()
                .filter(|uuid| !uuid.is_nil())
                .ok_or(AuthError::Invalid)
        };
        let org = id(&ticket.org_id)?;
        Ok((
            User {
                iss: ticket.issuer,
                sub: id(&ticket.subject)?,
                org_id: Some(org),
            },
            org,
            ticket.scopes,
        ))
    }

    async fn key(&self, kid: &str) -> Result<DecodingKey, AuthError> {
        let mut cache = self.cache.lock().await;
        let now = Instant::now();
        if let Some(saved) = cache.as_ref().filter(|s| now < s.expires) {
            if let Some(jwk) = saved.keys.find(kid) {
                return DecodingKey::from_jwk(jwk).map_err(|_| AuthError::Unavailable);
            }
            // Coalesce unknown-kid refreshes during rotation.
            if now.duration_since(saved.fetched) < Duration::from_secs(2) {
                return Err(AuthError::Invalid);
            }
        }
        let reply = self
            .client
            .clone()
            .get_verification_keys(rpc::GetVerificationKeysRequest {})
            .await
            .map_err(|_| AuthError::Unavailable)?
            .into_inner();
        if reply.issuer != self.issuer {
            return Err(AuthError::Unavailable);
        }
        let keys: JwkSet =
            serde_json::from_str(&reply.jwks_json).map_err(|_| AuthError::Unavailable)?;
        if keys.keys.is_empty() {
            return Err(AuthError::Unavailable);
        }
        let result = keys
            .find(kid)
            .ok_or(AuthError::Invalid)
            .and_then(|key| DecodingKey::from_jwk(key).map_err(|_| AuthError::Unavailable));
        let fetched = Instant::now();
        *cache = Some(CachedKeys {
            keys,
            fetched,
            expires: fetched + Duration::from_secs(reply.max_age_seconds.min(300).into()),
        });
        result
    }

    pub async fn verify(&self, token: &str, online: bool) -> Result<User, AuthError> {
        if token.len() > 8192 {
            return Err(AuthError::Invalid);
        }
        let header = decode_header(token).map_err(|_| AuthError::Invalid)?;
        if header.typ.as_deref() != Some("at+jwt") || header.alg != Algorithm::RS256 {
            return Err(AuthError::Invalid);
        }
        let key = self
            .key(header.kid.as_deref().ok_or(AuthError::Invalid)?)
            .await?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 0;
        validation.validate_nbf = true;
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&["psi-api"]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let claims = decode::<AccessClaims>(token, &key, &validation)
            .map_err(|_| AuthError::Invalid)?
            .claims;
        let now = Utc::now().timestamp();
        let user = claims.user;
        if claims.aud != "psi-api"
            || claims.exp <= now
            || claims.iat > now
            || claims.exp.saturating_sub(claims.iat) > 300
        {
            return Err(AuthError::Invalid);
        }
        if online {
            let active = self
                .client
                .clone()
                .introspect(rpc::IntrospectRequest {
                    token: token.into(),
                })
                .await
                .map_err(|_| AuthError::Unavailable)?
                .into_inner();
            if !active.active
                || active.issuer != user.iss
                || active.subject != user.sub.to_string()
                || active.audience != claims.aud
                || active.expires_at_unix <= Utc::now().timestamp()
                || active.org_id != user.org_id.map(|id| id.to_string()).unwrap_or_default()
            {
                return Err(AuthError::Invalid);
            }
        }
        Ok(user)
    }
}

pub mod integration {
    tonic::include_proto!("integration.v1");
}

pub fn workload_channel(
    endpoint: String,
    ca: Vec<u8>,
    cert: Vec<u8>,
    key: Vec<u8>,
) -> Result<Channel> {
    let endpoint = Endpoint::from_shared(endpoint)?;
    ensure!(
        endpoint.uri().scheme_str() == Some("https"),
        "internal gRPC requires HTTPS"
    );
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca))
        .identity(Identity::from_pem(cert, key));
    Ok(endpoint
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .tls_config(tls)?
        .connect_lazy())
}

/// Require a single, unambiguous workload identity in a TLS-verified leaf certificate.
pub fn workload_identity_matches(leaf: &[u8], expected: &str) -> bool {
    use x509_parser::{extensions::GeneralName, parse_x509_certificate};
    let Ok((_, cert)) = parse_x509_certificate(leaf) else {
        return false;
    };
    let Ok(Some(names)) = cert.subject_alternative_name() else {
        return false;
    };
    let mut uris = names
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    uris.next() == Some(expected) && uris.next().is_none()
}

pub mod inbox;
pub use trade_scan;

pub mod reversal {
    tonic::include_proto!("psi.v1");
}

pub mod directory {
    tonic::include_proto!("directory.v1");
}

pub mod finance {
    tonic::include_proto!("finance.v1");
}

#[allow(clippy::result_large_err)]
fn clock_interceptor(clock: psi_clock::Clock) -> impl tonic::service::Interceptor + Clone {
    move |request: tonic::Request<()>| {
        if clock.healthy() {
            Ok(request)
        } else {
            Err(tonic::Status::unavailable("CLOCK_UNTRUSTED"))
        }
    }
}
