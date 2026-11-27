use anyhow::{Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

pub fn login_name(input: &str) -> Option<(&str, String)> {
    let display = input.trim();
    let valid =
        |s: &str| (1..=128).contains(&s.chars().count()) && !s.chars().any(char::is_control);
    if !valid(display) {
        return None;
    }
    let key = folded(display);
    valid(&key).then_some((display, key))
}

fn folded(value: &str) -> String {
    value.nfkc().case_fold().nfkc().collect()
}

pub fn redact_login_name<'a>(reason: &'a str, login_name: &str) -> &'a str {
    if !login_name.is_empty() && folded(reason).contains(&folded(login_name)) {
        "[redacted]"
    } else {
        reason
    }
}

pub fn password_allowed(password: &str) -> bool {
    (12..=128).contains(&password.chars().count())
        && !COMMON_PASSWORDS
            .lines()
            .any(|weak| weak.eq_ignore_ascii_case(password))
}

const COMMON_PASSWORDS: &str = include_str!("weak-passwords.txt");

pub fn hash_password(password: &str) -> Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|hash| hash.to_string())
        .map_err(|error| anyhow!("failed to hash password: {error}"))
}

pub fn verify_password(password: &str, encoded: &str) -> bool {
    PasswordHash::new(encoded).ok().is_some_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

pub fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn is_token(value: &str) -> bool {
    value.len() == 43 && URL_SAFE_NO_PAD.decode(value).is_ok_and(|v| v.len() == 32)
}

pub fn is_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

pub fn sha256(value: &str) -> Vec<u8> {
    Sha256::digest(value).to_vec()
}

pub fn pkce(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(value))
}

pub fn constant_eq(left: &[u8], right: &[u8]) -> bool {
    bool::from(left.ct_eq(right))
}

pub fn digest(key: &[u8], label: &str, values: &[&str]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts all key lengths");
    for value in std::iter::once(&label).chain(values) {
        mac.update(&(value.len() as u64).to_be_bytes());
        mac.update(value.as_bytes());
    }
    mac.finalize().into_bytes().to_vec()
}

/// An offline list of SHA-1 hashes such as a deployment-curated breached password set.
#[derive(Default)]
pub struct CompromisedPasswords(std::collections::HashSet<[u8; 20]>);

impl CompromisedPasswords {
    pub fn load(reader: impl std::io::BufRead) -> Result<Self> {
        let mut hashes = std::collections::HashSet::new();
        for line in reader.lines() {
            let line = line?;
            let value = line
                .split(':')
                .next()
                .expect("split produces one item")
                .trim();
            if value.is_empty() {
                continue;
            }
            let mut digest = [0; 20];
            hex::decode_to_slice(value, &mut digest)
                .map_err(|_| anyhow!("invalid compromised password SHA-1 digest"))?;
            hashes.insert(digest);
            anyhow::ensure!(
                hashes.len() <= 5_000_000,
                "compromised password digest set exceeds in-memory limit"
            );
        }
        Ok(Self(hashes))
    }

    pub fn contains(&self, password: &str) -> bool {
        !self.0.is_empty()
            && self
                .0
                .contains(&<[u8; 20]>::from(sha1::Sha1::digest(password.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_names_share_normalized_keys() {
        let (_, display_key) = login_name("  Ｓtraße  ").unwrap();
        assert_eq!(display_key, login_name("STRASSE").unwrap().1);
        assert!(login_name("user\u{0000}name").is_none());
        assert_eq!(
            redact_login_name("Renamed Ｓtraße", "strasse"),
            "[redacted]"
        );
    }

    #[test]
    fn pkce_matches_the_s256_example() {
        assert_eq!(
            pkce("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn password_policy_matches_offline_breach_hashes() {
        let password = "a long compromised example";
        let encoded = format!("{:x}:15\n", sha1::Sha1::digest(password));
        let compromised = CompromisedPasswords::load(encoded.as_bytes()).unwrap();
        assert!(compromised.contains(password));
        assert!(!compromised.contains("another long password"));
        assert!(!password_allowed("password1234"));
    }
}
