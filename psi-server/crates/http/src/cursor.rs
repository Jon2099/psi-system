use crate::Error;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Scope {
    pub resource: [u8; 32],
    pub issuer: String,
    pub subject: Uuid,
    pub org: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grants: Option<GrantScope>,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct GrantScope {
    pub target_version: Option<i64>,
    pub authorization: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct Cursor<P> {
    scope: Scope,
    after: P,
    expires: i64,
}

pub(crate) fn encode(key: &[u8], scope: Scope, after: impl Serialize) -> String {
    let bytes = serde_json::to_vec(&Cursor {
        scope,
        after,
        expires: Utc::now().timestamp() + 900,
    })
    .expect("cursor serialization");
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(&bytes);
    format!(
        "{}.{}",
        B64.encode(bytes),
        B64.encode(mac.finalize().into_bytes())
    )
}
pub(crate) fn decode<P: serde::de::DeserializeOwned>(
    key: &[u8],
    text: &str,
    scope: &Scope,
) -> Result<P, Error> {
    if text.len() > 4096 {
        return Err(Error::Invalid);
    }
    let (data, sig) = text.split_once('.').ok_or(Error::Invalid)?;
    let data = B64.decode(data).map_err(|_| Error::Invalid)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(&data);
    mac.verify_slice(&B64.decode(sig).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?;
    let cursor: Cursor<P> = serde_json::from_slice(&data).map_err(|_| Error::Invalid)?;
    if cursor.scope.resource != scope.resource
        || cursor.scope.issuer != scope.issuer
        || cursor.scope.subject != scope.subject
        || cursor.scope.org != scope.org
    {
        return Err(Error::Invalid);
    }
    if cursor.expires <= Utc::now().timestamp() {
        return Err(Error::Expired);
    }
    if let (Some(old), Some(now)) = (&cursor.scope.grants, &scope.grants)
        && old.target_version != now.target_version
        && let Some(v) = now.target_version
    {
        return Err(Error::MemberVersion(v));
    }
    if cursor.scope.grants != scope.grants {
        return Err(Error::Invalid);
    }
    Ok(cursor.after)
}
