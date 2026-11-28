use anyhow::{Context, Result, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use rsa::{RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Confirmation {
    pub jkt: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AccessClaims {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<Confirmation>,
    pub iss: String,
    pub sub: Uuid,
    pub aud: String,
    pub client_id: String,
    pub sid: Uuid,
    pub grant_id: Uuid,
    pub jti: Uuid,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<Uuid>,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Serialize, Deserialize)]
pub struct IdClaims {
    pub iss: String,
    pub sub: Uuid,
    pub aud: String,
    pub sid: Uuid,
    pub auth_time: i64,
    pub nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_username: Option<String>,
    pub iat: i64,
    pub exp: i64,
}

pub struct VerificationKey {
    kid: String,
    decoder: DecodingKey,
    jwk: Value,
}

impl VerificationKey {
    pub fn from_pem(public: &str) -> Result<Self> {
        let key = RsaPublicKey::from_public_key_pem(public).context("decode RSA public key")?;
        ensure!(key.n().bits() >= 2048, "RSA key must be at least 2048 bits");
        let n = URL_SAFE_NO_PAD.encode(key.n().to_bytes_be());
        let e = URL_SAFE_NO_PAD.encode(key.e().to_bytes_be());
        let thumbprint = json!({"e":e, "kty":"RSA", "n":n}).to_string();
        let kid = URL_SAFE_NO_PAD.encode(Sha256::digest(thumbprint));
        let decoder = DecodingKey::from_rsa_components(&n, &e)?;
        let jwk = json!({"kid":kid, "kty":"RSA", "n":n, "e":e, "alg":"RS256", "use":"sig"});
        Ok(Self { kid, decoder, jwk })
    }
}

pub enum Signer {
    Local(EncodingKey),
    Transit(Transit),
}

impl Signer {
    pub fn local(private: &[u8]) -> Result<Self> {
        Ok(Self::Local(EncodingKey::from_rsa_pem(private)?))
    }
}

pub struct Transit {
    client: reqwest::Client,
    endpoint: reqwest::Url,
    credential: String,
    version: u32,
}

impl Transit {
    pub fn new(endpoint: &str, credential: String, version: u32) -> Result<Self> {
        let endpoint = reqwest::Url::parse(endpoint)?;
        ensure!(
            endpoint.scheme() == "https"
                && endpoint.host().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none()
                && version > 0
                && !credential.is_empty(),
            "invalid transit signing configuration"
        );
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?;
        Ok(Self {
            client,
            endpoint,
            credential,
            version,
        })
    }

    async fn sign(&self, input: String) -> Result<String> {
        #[derive(Deserialize)]
        struct Signed {
            data: SignedData,
        }
        #[derive(Deserialize)]
        struct SignedData {
            signature: String,
        }
        let response = self
            .client
            .post(self.endpoint.clone())
            .header("X-Vault-Token", &self.credential)
            .json(
                &json!({"input":STANDARD.encode(input.as_bytes()),"key_version":self.version,
                "hash_algorithm":"sha2-256","signature_algorithm":"pkcs1v15","prehashed":false}),
            )
            .send()
            .await?
            .error_for_status()?
            .json::<Signed>()
            .await?;
        let prefix = format!("vault:v{}:", self.version);
        let signature = response
            .data
            .signature
            .strip_prefix(&prefix)
            .context("unexpected transit signature version")?;
        Ok(format!(
            "{input}.{}",
            URL_SAFE_NO_PAD.encode(STANDARD.decode(signature)?)
        ))
    }
}

pub struct SigningKeys {
    signing: Signer,
    active_kid: String,
    verifying: BTreeMap<String, VerificationKey>,
}

impl SigningKeys {
    pub async fn new(
        signing: Signer,
        current: VerificationKey,
        others: Vec<VerificationKey>,
    ) -> Result<Self> {
        let active_kid = current.kid.clone();
        let mut verifying: BTreeMap<_, _> = others
            .into_iter()
            .map(|key| (key.kid.clone(), key))
            .collect();
        verifying.insert(current.kid.clone(), current);
        let result = Self {
            signing,
            active_kid,
            verifying,
        };
        result.probe().await?;
        Ok(result)
    }

    pub async fn probe(&self) -> Result<()> {
        let probe = self.sign("JWT", &json!({"ready":true})).await?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        decode::<Value>(
            &probe,
            &self.verifying[&self.active_kid].decoder,
            &validation,
        )
        .context("match signing keys")?;
        Ok(())
    }

    pub fn jwks(&self) -> Value {
        json!({"keys":self.verifying.values().map(|key|&key.jwk).collect::<Vec<_>>()})
    }

    pub async fn sign(&self, typ: &str, claims: &impl Serialize) -> Result<String> {
        let mut header = Header::new(Algorithm::RS256);
        header.typ = Some(typ.into());
        header.kid = Some(self.active_kid.clone());
        match &self.signing {
            Signer::Local(signing) => Ok(encode(&header, claims, signing)?),
            Signer::Transit(transit) => {
                let input = format!(
                    "{}.{}",
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
                    URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?)
                );
                transit.sign(input).await
            }
        }
    }

    fn validation(
        &self,
        token: &str,
        typ: &str,
        issuer: &str,
        audience: Option<&str>,
    ) -> Option<(&DecodingKey, Validation)> {
        if token.len() > 8192 {
            return None;
        }
        let header = decode_header(token).ok()?;
        if header.typ.as_deref() != Some(typ) {
            return None;
        }
        let key = self.verifying.get(header.kid.as_deref()?)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 0;
        validation.validate_nbf = true;
        validation.set_issuer(&[issuer]);
        if let Some(audience) = audience {
            validation.set_audience(&[audience]);
        } else {
            validation.validate_aud = false;
        }
        Some((&key.decoder, validation))
    }

    pub fn verify_access(&self, token: &str, issuer: &str, audience: &str) -> Option<AccessClaims> {
        let (key, validation) = self.validation(token, "at+jwt", issuer, Some(audience))?;
        let claims = decode::<AccessClaims>(token, key, &validation).ok()?.claims;
        (chrono::Utc::now().timestamp() < claims.exp).then_some(claims)
    }

    pub fn verify_id_hint(&self, token: &str, issuer: &str) -> Option<IdClaims> {
        let (key, mut validation) = self.validation(token, "JWT", issuer, None)?;
        // RP logout may use an expired token as a hint for a current session.
        validation.validate_exp = false;
        Some(decode::<IdClaims>(token, key, &validation).ok()?.claims)
    }
}
