use crate::{
    error::Error,
    rpc::{IntrospectRequest, IntrospectResponse, token_service_client::TokenServiceClient},
    setting,
    transport::https,
};
use account_delegation_client::{AdmissionOperation, GrantContext};
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, Method, Uri};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::DecodePrivateKey,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::{sync::Arc, time::Duration};
use tonic::transport::Channel;
use uuid::Uuid;

pub fn digest(value: impl AsRef<[u8]>) -> Vec<u8> {
    Sha256::digest(value.as_ref()).to_vec()
}

pub fn fingerprint(value: impl AsRef<[u8]>) -> String {
    B64.encode(digest(value))
}

pub fn secret(name: &str) -> Result<Vec<u8>> {
    let bytes = B64.decode(setting(name)?)?;
    ensure!(bytes.len() == 32, "{name} requires a 32-byte base64url key");
    Ok(bytes)
}

pub fn mac(key: &[u8], data: &[u8]) -> Hmac<Sha256> {
    let mut tag = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key size");
    tag.update(data);
    tag
}

pub fn one<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let value = values.next()?.to_str().ok()?;
    (values.next().is_none() && value.len() <= 8192).then_some(value)
}

#[derive(Clone)]
pub struct Accounts {
    client: TokenServiceClient<Channel>,
    issuer: String,
}

impl Accounts {
    pub fn new(channel: Channel) -> Result<Self> {
        Ok(Self {
            client: TokenServiceClient::new(channel),
            issuer: setting("AGENT_ACCOUNT_ISSUER")?,
        })
    }

    pub async fn inspect(
        &self,
        token: &str,
        audience: &str,
        actor: &str,
    ) -> Result<IntrospectResponse, Error> {
        let mut request = tonic::Request::new(IntrospectRequest {
            token: token.into(),
        });
        request.set_timeout(Duration::from_secs(4));
        let data = self
            .client
            .clone()
            .introspect(request)
            .await
            .map_err(|error| {
                tracing::debug!(
                    audience,
                    rpc_code = ?error.code(),
                    busy = error.message() == "INTROSPECTION_BUSY",
                    "agent token verification unavailable"
                );
                Error::Unavailable
            })?
            .into_inner();
        if !data.active
            || data.issuer != self.issuer
            || data.audience != audience
            || data.actor != actor
            || data.expires_at_unix <= Utc::now().timestamp()
        {
            return Err(Error::Unauthorized);
        }
        Ok(data)
    }
}

#[derive(Clone)]
pub struct Principal {
    pub issuer: String,
    pub subject: Uuid,
    pub org: Uuid,
    pub sid: Uuid,
    pub grant: Uuid,
    pub client: String,
    pub exp: i64,
    pub scopes: Vec<String>,
    pub jkt: Option<String>,
    pub token: String,
}

impl Principal {
    pub fn from_ticket(data: IntrospectResponse, token: &str) -> Result<Self, Error> {
        let id = |s: &str| {
            Uuid::parse_str(s)
                .ok()
                .filter(|id| !id.is_nil())
                .ok_or(Error::Unauthorized)
        };
        Ok(Self {
            issuer: data.issuer,
            subject: id(&data.subject)?,
            org: id(&data.org_id)?,
            sid: id(&data.session_id)?,
            grant: id(&data.grant_id)?,
            client: data.client_id,
            exp: data.expires_at_unix,
            scopes: data.scopes,
            jkt: data.cnf_jkt,
            token: token.into(),
        })
    }
}

#[derive(Clone)]
pub struct BrowserAuth {
    pub accounts: Accounts,
    pub nonce_key: Arc<Vec<u8>>,
    pub previous_nonce_key: Option<Arc<Vec<u8>>>,
    pub origin: String,
    pub prefix: String,
    pub allow_bearer: bool,
    pub signer: Arc<SigningKey>,
    pub kid: String,
    restored: Option<Uuid>,
    intake_after: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProofHeader {
    alg: String,
    typ: String,
    jwk: PublicKey,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicKey {
    kty: String,
    crv: String,
    x: String,
    y: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    htm: String,
    htu: String,
    jti: String,
    iat: i64,
    ath: String,
    nonce: Option<String>,
}

impl BrowserAuth {
    pub fn load(accounts: Accounts, restored: Option<Uuid>) -> Result<Self> {
        let origin = https(&setting("AGENT_PUBLIC_ORIGIN")?)?;
        ensure!(
            origin.path() == "/",
            "AGENT_PUBLIC_ORIGIN must contain only the origin"
        );
        let prefix = std::env::var("AGENT_PUBLIC_PREFIX").unwrap_or_default();
        ensure!(
            prefix.is_empty()
                || (prefix.starts_with('/')
                    && !prefix.ends_with('/')
                    && prefix[1..].split('/').all(|part| !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))),
            "invalid AGENT_PUBLIC_PREFIX"
        );
        let pem = std::fs::read_to_string(setting("AGENT_ADMISSION_KEY")?)?;
        let signer =
            SigningKey::from_pkcs8_pem(&pem).context("invalid P-256 admission signing key")?;
        Ok(Self {
            accounts,
            nonce_key: Arc::new(secret("AGENT_DPOP_NONCE_KEY")?),
            previous_nonce_key: std::env::var_os("AGENT_DPOP_PREVIOUS_NONCE_KEY")
                .map(|_| secret("AGENT_DPOP_PREVIOUS_NONCE_KEY").map(Arc::new))
                .transpose()?,
            origin: origin.origin().ascii_serialization(),
            prefix,
            allow_bearer: std::env::var("AGENT_ALLOW_BEARER").as_deref() == Ok("true"),
            signer: Arc::new(signer),
            kid: setting("AGENT_ADMISSION_KID")?,
            restored,
            intake_after: setting("AGENT_DPOP_INTAKE_AFTER")
                .ok()
                .map(|value| value.parse())
                .transpose()
                .context("invalid AGENT_DPOP_INTAKE_AFTER")?,
        })
    }

    fn nonce_data(&self, jkt: &str, expiry: i64) -> String {
        match self.restored {
            Some(id) => format!("agent-resource-v2:{id}:{expiry}:{jkt}"),
            None => format!("agent-resource-v1:{expiry}:{jkt}"),
        }
    }

    fn nonce(&self, jkt: &str, expiry: i64) -> String {
        let data = self.nonce_data(jkt, expiry);
        format!(
            "{expiry}.{}",
            B64.encode(
                mac(&self.nonce_key, data.as_bytes())
                    .finalize()
                    .into_bytes()
            )
        )
    }

    fn valid_nonce(&self, token: &str, jkt: &str, now: i64) -> bool {
        let Some((expiry, tag)) = token.split_once('.') else {
            return false;
        };
        let Ok(expiry) = expiry.parse::<i64>() else {
            return false;
        };
        let Ok(tag) = B64.decode(tag) else {
            return false;
        };
        let data = self.nonce_data(jkt, expiry);
        expiry > now
            && expiry <= now + 120
            && (mac(&self.nonce_key, data.as_bytes())
                .verify_slice(&tag)
                .is_ok()
                || self
                    .previous_nonce_key
                    .as_ref()
                    .is_some_and(|key| mac(key, data.as_bytes()).verify_slice(&tag).is_ok()))
    }

    async fn intake_clock(&self, db: &mut PgConnection) -> Result<i64, Error> {
        let (now, restored, complete): (DateTime<Utc>, Option<Uuid>, bool) = sqlx::query_as(
            "select clock_timestamp(),s.restore_id,s.last_seq is not null
             from (values (true)) as v(singleton) left join agent_restore_state s using(singleton)",
        )
        .fetch_one(db)
        .await?;
        if restored != self.restored
            || (restored.is_some() && !complete)
            || self.intake_after.is_some_and(|after| now < after)
        {
            return Err(Error::ReplayUnavailable);
        }
        Ok(now.timestamp())
    }

    pub async fn authenticate(
        &self,
        db: &PgPool,
        headers: &HeaderMap,
        method: &Method,
        uri: &Uri,
    ) -> Result<Principal, Error> {
        let authorization = one(headers, "authorization").ok_or(Error::Unauthorized)?;
        let (kind, token) = authorization.split_once(' ').ok_or(Error::Unauthorized)?;
        if token.is_empty() || !matches!(kind, "DPoP" | "Bearer") {
            return Err(Error::Unauthorized);
        }
        let data = self.accounts.inspect(token, "agent-api", "").await?;
        if kind != data.token_type {
            return Err(Error::Unauthorized);
        }
        let principal = Principal::from_ticket(data, token)?;
        match (&principal.jkt, kind) {
            (Some(jkt), "DPoP") => self.proof(db, headers, method, uri, jkt, token).await?,
            (None, "Bearer") if self.allow_bearer && !headers.contains_key("dpop") => {
                self.intake_clock(&mut *db.acquire().await?).await?;
            }
            _ => return Err(Error::Unauthorized),
        }
        let org = one(headers, "x-org-id")
            .and_then(|text| Uuid::parse_str(text).ok())
            .ok_or(Error::Invalid)?;
        if org != principal.org
            || !principal
                .scopes
                .iter()
                .any(|s| crate::business::known_scope(s))
        {
            return Err(Error::Forbidden);
        }
        Ok(principal)
    }

    async fn proof(
        &self,
        db: &PgPool,
        headers: &HeaderMap,
        method: &Method,
        uri: &Uri,
        jkt: &str,
        token: &str,
    ) -> Result<(), Error> {
        let invalid = || Error::Proof;
        let proof = one(headers, "dpop").ok_or_else(invalid)?;
        let (protected, _) = proof.split_once('.').ok_or_else(invalid)?;
        let header: ProofHeader =
            serde_json::from_slice(&B64.decode(protected).map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
        let key = header.jwk;
        let coordinate = |v: &str| B64.decode(v).is_ok_and(|bytes| bytes.len() == 32);
        if header.alg != "ES256"
            || !header.typ.eq_ignore_ascii_case("dpop+jwt")
            || key.kty != "EC"
            || key.crv != "P-256"
            || !coordinate(&key.x)
            || !coordinate(&key.y)
            || fingerprint(format!(
                r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
                key.x, key.y
            )) != jkt
        {
            return Err(invalid());
        }
        let key = DecodingKey::from_ec_components(&key.x, &key.y).map_err(|_| invalid())?;
        let mut validation = Validation::new(Algorithm::ES256);
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        let claims = decode::<Proof>(proof, &key, &validation)
            .map_err(|_| invalid())?
            .claims;
        let path = uri.path();
        if !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_'))
            || claims.htu != format!("{}{}{path}", self.origin, self.prefix)
            || claims.htm != method.as_str()
            || claims.ath != fingerprint(token)
            || claims.jti.is_empty()
            || claims.jti.len() > 128
        {
            return Err(invalid());
        }
        let mut conn = db.acquire().await?;
        let now = self.intake_clock(&mut conn).await?;
        const MAX_PROOF_AGE: i64 = 60;
        const MAX_CLOCK_LEAD: i64 = 5;
        const REPLAY_RETENTION_MARGIN: i64 = 15;
        if !(now - MAX_PROOF_AGE..=now + MAX_CLOCK_LEAD).contains(&claims.iat) {
            return Err(invalid());
        }
        if !claims
            .nonce
            .as_deref()
            .is_some_and(|nonce| self.valid_nonce(nonce, jkt, now))
        {
            return Err(Error::Nonce(self.nonce(jkt, now + 120)));
        }
        let inserted = sqlx::query(
            "insert into agent_proof_replay(jkt,jti_digest,expires_at)
             select $1,$2,to_timestamp($3::bigint+$5::bigint+$7::bigint)
             where $3 between floor(extract(epoch from clock_timestamp()))-$5::bigint
                          and floor(extract(epoch from clock_timestamp()))+$6::bigint
             and $4::uuid is not distinct from (select restore_id from agent_restore_state where singleton)
             and not exists (select 1 from agent_restore_state where singleton and last_seq is null)
             on conflict do nothing",
        )
        .bind(jkt)
        .bind(digest(claims.jti))
        .bind(claims.iat)
        .bind(self.restored)
        .bind(MAX_PROOF_AGE)
        .bind(MAX_CLOCK_LEAD)
        .bind(REPLAY_RETENTION_MARGIN)
        .execute(&mut *conn)
        .await?;
        if inserted.rows_affected() != 1 {
            self.intake_clock(&mut conn).await?;
            return Err(invalid());
        }
        Ok(())
    }

    pub fn admission(
        &self,
        user: &Principal,
        operation: &AdmissionOperation,
        deadline: i64,
    ) -> Result<Credential, Error> {
        let expiry = user.exp.min(deadline);
        let now = Utc::now().timestamp();
        if expiry <= now {
            return Err(Error::Unauthorized);
        }
        let receipt = if let Some(jkt) = &user.jkt {
            let header = json!({"alg":"ES256","typ":"psi-agent-admission+jwt","kid":self.kid});
            let optional = |value: &str| Uuid::parse_str(value).ok();
            let claims = json!({
                "iss":"agent-api", "aud":"account-exchange", "actor":"agent-worker",
                "purpose": operation.purpose, "run_id": operation.run_id,
                "read_id": optional(&operation.read_id), "evidence_id": optional(&operation.evidence_id),
                "request_hash": operation.request_hash, "sub":user.subject, "sid":user.sid,
                "grant_id":user.grant, "org_id":user.org, "scopes":user.scopes,
                "ath":fingerprint(&user.token), "jkt":jkt, "iat":now, "exp":expiry
            });
            let protected = format!(
                "{}.{}",
                B64.encode(header.to_string()),
                B64.encode(claims.to_string())
            );
            let signature: Signature = self
                .signer
                .try_sign(protected.as_bytes())
                .map_err(|_| Error::Unavailable)?;
            Some(format!("{protected}.{}", B64.encode(signature.to_bytes())))
        } else {
            None
        };
        Ok(Credential {
            grant: user.grant,
            subject: user.subject,
            org: user.org,
            client: Some(user.client.clone()),
            token: user.token.clone(),
            scopes: user.scopes.clone(),
            receipt,
            expiry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(restored: Option<Uuid>, intake_after: Option<DateTime<Utc>>) -> BrowserAuth {
        BrowserAuth {
            accounts: Accounts {
                client: TokenServiceClient::new(
                    Channel::from_static("http://127.0.0.1:1").connect_lazy(),
                ),
                issuer: "https://fixture.example".into(),
            },
            nonce_key: Arc::new(vec![1; 32]),
            previous_nonce_key: Some(Arc::new(vec![2; 32])),
            origin: "https://fixture.example".into(),
            prefix: "/agent".into(),
            allow_bearer: false,
            signer: Arc::new(SigningKey::from_slice(&[3; 32]).unwrap()),
            kid: "fixture".into(),
            restored,
            intake_after,
        }
    }

    #[tokio::test]
    async fn restored_nonce_changes_scope_without_changing_key_rotation() {
        let before = browser(None, None);
        let first = browser(Some(Uuid::new_v4()), None);
        let second = browser(Some(Uuid::new_v4()), None);
        let old = before.nonce("holder", 1100);
        assert!(before.valid_nonce(&old, "holder", 1000));
        assert!(!first.valid_nonce(&old, "holder", 1000));
        let mut previous = first.clone();
        previous.nonce_key = previous.previous_nonce_key.clone().unwrap();
        let rotated = previous.nonce("holder", 1100);
        assert!(first.valid_nonce(&rotated, "holder", 1000));
        assert!(!second.valid_nonce(&rotated, "holder", 1000));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn replay_intake_follows_database_clock_and_recovery_generation(db: PgPool) {
        let mut conn = db.acquire().await.unwrap();
        let before = browser(None, None);
        let now = before.intake_clock(&mut conn).await.unwrap();
        let later = DateTime::from_timestamp(now + 10, 0).unwrap();
        let paused = browser(None, Some(later));
        assert!(matches!(
            paused.intake_clock(&mut conn).await,
            Err(Error::ReplayUnavailable)
        ));
        let ended = browser(None, Some(DateTime::from_timestamp(now, 0).unwrap()));
        assert!(ended.intake_clock(&mut conn).await.is_ok());

        let id = Uuid::new_v4();
        let after = browser(Some(id), None);
        sqlx::query("insert into agent_restore_state(restore_id) values($1)")
            .bind(id)
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(matches!(
            after.intake_clock(&mut conn).await,
            Err(Error::ReplayUnavailable)
        ));
        sqlx::query("update agent_restore_state set last_seq=0")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(matches!(
            before.intake_clock(&mut conn).await,
            Err(Error::ReplayUnavailable)
        ));
        assert!(after.intake_clock(&mut conn).await.is_ok());
    }
}

#[derive(Serialize, Deserialize)]
pub struct Credential {
    pub grant: Uuid,
    pub subject: Uuid,
    pub org: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub token: String,
    pub scopes: Vec<String>,
    pub receipt: Option<String>,
    pub expiry: i64,
}

impl Credential {
    pub fn context(&self) -> GrantContext {
        GrantContext {
            grant_id: self.grant,
            subject: self.subject,
            org_id: self.org,
        }
    }
}
