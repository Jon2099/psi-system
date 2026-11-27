use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    targets: Vec<Target>,
    ca_file: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub org_id: Uuid,
    pub member_id: Uuid,
    pub target_ref: String,
    pub endpoint: String,
    pub bearer_token: Option<String>,
    pub idempotency_window_seconds: Option<u32>,
    pub channel: Channel,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Email,
    Webhook,
}

impl Channel {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Webhook => "webhook",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Binding {
    org_id: Uuid,
    member_id: Uuid,
    target_ref: String,
    channel: Channel,
    route_hash: String,
    window_secs: u32,
}

pub struct Dispatcher {
    pub(crate) bindings: Vec<Binding>,
    pub(super) client: Client,
    pub(super) targets: HashMap<(Uuid, Channel, String), Target>,
}

impl Dispatcher {
    pub fn load(path: &Path) -> Result<Self> {
        let settings: Settings = serde_json::from_slice(&std::fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("invalid alert channel configuration"))?;
        let mut builder = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10));
        if let Some(path) = settings.ca_file {
            builder = builder
                .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(path)?)?);
        }
        let mut targets = HashMap::new();
        let mut bindings = Vec::new();
        for t in settings.targets {
            let url = Url::parse(&t.endpoint).context("invalid alert endpoint")?;
            ensure!(
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none(),
                "expected HTTPS alert endpoint without user info or fragment"
            );
            ensure!(
                !t.org_id.is_nil()
                    && !t.member_id.is_nil()
                    && (1..=96).contains(&t.target_ref.len())
                    && t.target_ref
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)),
                "missing alert tenant, member or target"
            );
            if let Some(token) = &t.bearer_token {
                ensure!(
                    !token.is_empty() && HeaderValue::from_str(token).is_ok(),
                    "invalid alert credential"
                );
            }
            let mailbox = |v: &str| v.contains('@') && !v.chars().any(|c| c.is_control());
            match t.channel {
                Channel::Email => ensure!(
                    t.from.as_deref().is_some_and(mailbox) && t.to.as_deref().is_some_and(mailbox),
                    "email requires sender and recipient"
                ),
                Channel::Webhook => ensure!(
                    t.from.is_none() && t.to.is_none(),
                    "unexpected email addresses for webhook"
                ),
            }
            let window = t.idempotency_window_seconds.unwrap_or(0);
            ensure!(
                window == 0 || (31..=i32::MAX as u32).contains(&window),
                "idempotency window must cover a request timeout"
            );
            // Credentials can rotate. A changed destination or deduplication contract requires a new target reference.
            let identity = serde_json::to_vec(&(
                t.org_id,
                t.member_id,
                t.channel,
                url.as_str(),
                &t.from,
                &t.to,
                window,
            ))?;
            bindings.push(Binding {
                org_id: t.org_id,
                member_id: t.member_id,
                target_ref: t.target_ref.clone(),
                channel: t.channel,
                route_hash: format!("{:x}", Sha256::digest(identity)),
                window_secs: window,
            });
            ensure!(
                targets
                    .insert((t.org_id, t.channel, t.target_ref.clone()), t)
                    .is_none(),
                "duplicate alert target reference"
            );
        }
        Ok(Self {
            targets,
            bindings,
            client: builder.build()?,
        })
    }
}

impl Target {
    pub(super) fn body(&self, notice: &Value) -> Value {
        match self.channel {
            Channel::Webhook => notice.clone(),
            Channel::Email => {
                serde_json::json!({"from":self.from,"to":[self.to],"subject":notice["subject"],"text":notice["text"]})
            }
        }
    }
}
