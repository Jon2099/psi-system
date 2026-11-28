//! Account-side DPoP proof verification and the independent Agent admission signature.
use crate::{App, Failure, Reply, internal::rpc::AdmissionOperation, json_response};
use account_identity::{constant_eq, digest, is_token, pkce, sha256};
use account_oidc::AccessClaims;
use anyhow::{Context, ensure};
use axum::{http::HeaderMap, response::Response};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sqlx::PgConnection;
use std::{collections::BTreeMap, env};
use tonic::Status;
use uuid::Uuid;

pub async fn allows_binding(
    db: &mut PgConnection,
    client: &str,
    aud: &str,
    jkt: Option<&str>,
) -> Reply<bool> {
    if aud != crate::delegation::ROOT {
        return Ok(jkt.is_none());
    }
    let mode: Option<String> = sqlx::query_scalar(
        "select dpop_mode from client_audience where client_id=$1 and audience=$2 and enabled for share"
    ).bind(client).bind(aud).fetch_optional(db).await?;
    Ok(match (mode.as_deref(), jkt) {
        (Some("off" | "optional"), None) => true,
        (Some("optional" | "required"), Some(jkt)) => is_token(jkt),
        _ => false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicKey {
    crv: String,
    kty: String,
    x: String,
    y: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    key_use: Option<String>,
    key_ops: Option<Vec<String>>,
    #[serde(rename = "ext")]
    _extractable: Option<bool>,
    #[serde(rename = "kid")]
    _key_id: Option<String>,
}

impl PublicKey {
    fn decoding_key(&self) -> Option<DecodingKey> {
        if self.kty != "EC"
            || self.crv != "P-256"
            || !is_token(&self.x)
            || !is_token(&self.y)
            || self.alg.as_deref().is_some_and(|alg| alg != "ES256")
            || self.key_use.as_deref().is_some_and(|value| value != "sig")
            || self
                .key_ops
                .as_ref()
                .is_some_and(|ops| ops.as_slice() != ["verify"])
        {
            return None;
        }
        DecodingKey::from_ec_components(&self.x, &self.y).ok()
    }

    fn thumbprint(&self) -> String {
        // The fixed fields and validated base64url coordinates require no JSON escaping.
        pkce(&format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
            self.x, self.y
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProofHeader {
    typ: String,
    alg: String,
    jwk: PublicKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    jti: String,
    htm: String,
    htu: String,
    iat: i64,
    nonce: Option<String>,
}

fn protected<T: DeserializeOwned>(jwt: &str) -> Option<T> {
    let (header, _) = jwt.split_once('.')?;
    if jwt.len() > 8192 || header.len() > 2048 {
        return None;
    }
    serde_json::from_slice(&B64.decode(header).ok()?).ok()
}

pub struct NonceKeys {
    current: Vec<u8>,
    previous: Option<Vec<u8>>,
    intake_after: Option<DateTime<Utc>>,
}

impl NonceKeys {
    pub fn load() -> anyhow::Result<Self> {
        fn configured(name: &str) -> anyhow::Result<Option<Vec<u8>>> {
            let Some(value) = env::var(name).ok().filter(|v| !v.is_empty()) else {
                return Ok(None);
            };
            let bytes = hex::decode(value).context("invalid DPoP nonce key encoding")?;
            ensure!(
                bytes.len() >= 32,
                "DPoP nonce key must have at least 32 bytes"
            );
            Ok(Some(bytes))
        }
        Ok(Self {
            current: match configured("ACCOUNT_DPOP_NONCE_KEY")? {
                Some(key) => key,
                None => crate::hmac_key("ACCOUNT_HMAC_KEY")?,
            },
            previous: configured("ACCOUNT_DPOP_PREVIOUS_NONCE_KEY")?,
            intake_after: env::var("ACCOUNT_DPOP_INTAKE_AFTER")
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| value.parse())
                .transpose()
                .context("invalid ACCOUNT_DPOP_INTAKE_AFTER")?,
        })
    }

    pub async fn check_intake(&self, db: &mut PgConnection) -> Reply<()> {
        if let Some(after) = self.intake_after
            && account_storage::now(db).await? < after
        {
            return Err(Failure::oauth(503, "temporarily_unavailable"));
        }
        Ok(())
    }

    fn challenge(key: &[u8], issuer: &str, jkt: &str, window: i64) -> String {
        B64.encode(digest(
            key,
            "token-dpop-nonce-v1",
            &[issuer, jkt, &window.to_string()],
        ))
    }

    fn accepts(&self, value: &str, issuer: &str, jkt: &str, window: i64) -> bool {
        std::iter::once(&self.current)
            .chain(self.previous.iter())
            .any(|key| {
                [window, window - 1].into_iter().any(|w| {
                    constant_eq(
                        value.as_bytes(),
                        Self::challenge(key, issuer, jkt, w).as_bytes(),
                    )
                })
            })
    }
}

pub async fn check_token_proof(
    app: &App,
    headers: &HeaderMap,
    expected: &str,
) -> Reply<Option<Response>> {
    let invalid = || Failure::oauth(400, "invalid_dpop_proof");
    let mut values = headers.get_all("dpop").iter();
    let jwt = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    if values.next().is_some() {
        return Err(invalid());
    }
    let header: ProofHeader = protected(jwt).ok_or_else(invalid)?;
    if header.alg != "ES256" || !header.typ.eq_ignore_ascii_case("dpop+jwt") {
        return Err(invalid());
    }
    let key = header.jwk.decoding_key().ok_or_else(invalid)?;
    let mut validation = Validation::new(Algorithm::ES256);
    validation.required_spec_claims.clear(); // Proofs use iat, not access-token exp.
    let proof = decode::<Proof>(jwt, &key, &validation)
        .map_err(|_| invalid())?
        .claims;
    if proof.htm != "POST"
        || proof.htu != format!("{}/oauth/token", app.issuer)
        || proof.jti.is_empty()
        || proof.jti.len() > 256
    {
        return Err(invalid());
    }
    if header.jwk.thumbprint() != expected {
        return Err(Failure::oauth(400, "invalid_grant"));
    }
    let mut db = app.login_db.acquire().await?;
    let now = account_storage::now(&mut db).await?.timestamp();
    if !(now - 60..=now + 5).contains(&proof.iat) {
        return Err(invalid());
    }
    let window = now / 60;
    if !proof
        .nonce
        .as_deref()
        .is_some_and(|value| app.nonce_keys.accepts(value, &app.issuer, expected, window))
    {
        let current = NonceKeys::challenge(&app.nonce_keys.current, &app.issuer, expected, window);
        let mut response = json_response(400, json!({"error":"use_dpop_nonce"}));
        response
            .headers_mut()
            .insert("dpop-nonce", current.parse().expect("base64url nonce"));
        return Ok(Some(response));
    }
    // Commit independently of the code/refresh transaction. Its rollback must not revive a proof.
    let occupied = sqlx::query(
        "insert into token_dpop_replay(jkt,jti_digest,expires_at)
         select $1,$2,to_timestamp($3::bigint+75)
         where $3 between floor(extract(epoch from clock_timestamp()))-60
                      and floor(extract(epoch from clock_timestamp()))+5
         on conflict do nothing",
    )
    .bind(expected)
    .bind(sha256(&proof.jti))
    .bind(proof.iat)
    .execute(&mut *db)
    .await?;
    if occupied.rows_affected() != 1 {
        return Err(invalid());
    }
    Ok(None)
}

pub type AdmissionKeys = BTreeMap<String, DecodingKey>;
pub fn admission_keys() -> anyhow::Result<AdmissionKeys> {
    let raw = env::var("ACCOUNT_AGENT_ADMISSION_KEYS_JSON")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "{}".into());
    let keys: BTreeMap<String, PublicKey> =
        serde_json::from_str(&raw).context("invalid Agent admission public keys")?;
    keys.into_iter()
        .map(|(id, jwk)| {
            ensure!(!id.is_empty() && id.len() <= 128, "invalid admission kid");
            Ok((
                id,
                jwk.decoding_key()
                    .context("invalid Agent admission EC key")?,
            ))
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmissionHeader {
    typ: String,
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    iss: String,
    aud: String,
    actor: String,
    purpose: String,
    run_id: Uuid,
    read_id: Option<Uuid>,
    evidence_id: Option<Uuid>,
    request_hash: String,
    sub: Uuid,
    sid: Uuid,
    grant_id: Uuid,
    org_id: Uuid,
    scopes: Vec<String>,
    ath: String,
    jkt: String,
    iat: i64,
    exp: i64,
}

pub fn admission_expiry(
    app: &App,
    jwt: &str,
    op: &AdmissionOperation,
    access: &str,
    claims: &AccessClaims,
    scopes: &[String],
) -> Result<DateTime<Utc>, Status> {
    let invalid = || Status::unauthenticated("invalid admission");
    let header: AdmissionHeader = protected(jwt).ok_or_else(invalid)?;
    if header.typ != "psi-agent-admission+jwt" || header.alg != "ES256" {
        return Err(invalid());
    }
    if app.admission_keys.is_empty() {
        return Err(Status::unavailable("ADMISSION_KEYS_UNAVAILABLE"));
    }
    let key = app.admission_keys.get(&header.kid).ok_or_else(invalid)?;
    let mut validation = Validation::new(Algorithm::ES256);
    validation.leeway = 0;
    validation.set_issuer(&["agent-api"]);
    validation.set_audience(&["account-exchange"]);
    let receipt = decode::<Admission>(jwt, key, &validation)
        .map_err(|_| invalid())?
        .claims;
    let now = Utc::now().timestamp();
    if receipt.iss != "agent-api"
        || receipt.aud != "account-exchange"
        || receipt.actor != crate::delegation::WORKER
        || receipt.iat < claims.iat
        || receipt.iat > now + 5
        || receipt.exp <= receipt.iat
        || receipt.exp <= now
        || receipt.exp > claims.exp
        || receipt.sub != claims.sub
        || receipt.sid != claims.sid
        || receipt.grant_id != claims.grant_id
        || Some(receipt.org_id) != claims.org_id
        || receipt.ath != pkce(access)
        || claims.cnf.as_ref().map(|c| &c.jkt) != Some(&receipt.jkt)
        || receipt.request_hash != op.request_hash
        || !is_token(&op.request_hash)
        || receipt.purpose != op.purpose
        || Some(receipt.run_id) != Uuid::parse_str(&op.run_id).ok()
        || !scopes.iter().all(|s| receipt.scopes.contains(s))
    {
        return Err(invalid());
    }
    let scope_matches = match receipt.purpose.as_str() {
        "run" => {
            receipt.read_id.is_none()
                && receipt.evidence_id.is_none()
                && op.read_id.is_empty()
                && op.evidence_id.is_empty()
        }
        "organization_read" => {
            receipt.read_id.is_some()
                && receipt.evidence_id.is_none()
                && receipt.read_id == Uuid::parse_str(&op.read_id).ok()
                && op.evidence_id.is_empty()
                && scopes.len() == 1
                && matches!(
                    scopes[0].as_str(),
                    "psi.inventory.read" | "finance.items.read"
                )
        }
        "evidence_read" => {
            receipt.read_id.is_some()
                && receipt.evidence_id.is_some()
                && receipt.read_id == Uuid::parse_str(&op.read_id).ok()
                && receipt.evidence_id == Uuid::parse_str(&op.evidence_id).ok()
        }
        _ => false,
    };
    if !scope_matches {
        return Err(invalid());
    }
    DateTime::from_timestamp(receipt.exp, 0).ok_or_else(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_rotation_preserves_only_the_live_windows_and_binding() {
        let keys = NonceKeys {
            current: vec![1; 32],
            previous: Some(vec![2; 32]),
            intake_after: None,
        };
        let challenge = NonceKeys::challenge(&[2; 32], "issuer", "key", 100);
        assert!(keys.accepts(&challenge, "issuer", "key", 100));
        assert!(keys.accepts(&challenge, "issuer", "key", 101));
        assert!(!keys.accepts(&challenge, "issuer", "key", 102));
        assert!(!keys.accepts(&challenge, "another", "key", 100));
        assert!(!keys.accepts(&challenge, "issuer", "other", 100));
        let retired = NonceKeys {
            current: keys.current,
            previous: None,
            intake_after: None,
        };
        assert!(!retired.accepts(&challenge, "issuer", "key", 100));
    }
}
