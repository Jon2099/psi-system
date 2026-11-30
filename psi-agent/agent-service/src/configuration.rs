use crate::{setting, transport};
use anyhow::{Context, Result, ensure};
use async_stream::stream;
use futures_util::Stream;
use nacos_sdk::api::{
    config::{ConfigChangeListener, ConfigResponse, ConfigServiceBuilder},
    plugin::{AuthContext, AuthPlugin, LoginIdentityContext, RequestResource},
    props::{CacheKind, ClientProps},
};
use reqwest::{Client, StatusCode, Url, header::HeaderValue};
use serde::Deserialize;
use std::{
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

const GROUP: &str = "PSI_AGENT";
const MAX_CONFIG_BYTES: usize = 131_072;
const TOPICS: [Topic; 3] = [Topic::Runtime, Topic::Quotas, Topic::Calendars];

#[derive(Clone, Copy)]
pub enum Topic {
    Runtime,
    Quotas,
    Calendars,
}

impl Topic {
    fn data_id(self) -> &'static str {
        match self {
            Self::Runtime => "worker.runtime.toml",
            Self::Quotas => "tenant-quotas.toml",
            Self::Calendars => "tenant-calendars.toml",
        }
    }
}

pub struct Feed {
    remote: Option<Remote>,
    models_data_id: Option<String>,
    channels: [watch::Sender<Option<Arc<str>>>; TOPICS.len()],
}

struct Remote {
    api: Url,
    namespace: String,
    sdk: Option<(String, u16)>,
    http: Client,
    identity: Option<Arc<Identity>>,
}

impl Feed {
    pub fn load() -> Result<Self> {
        let username = setting("AGENT_NACOS_USERNAME").ok();
        let password = setting("AGENT_NACOS_PASSWORD").ok();
        ensure!(
            username.is_some() == password.is_some(),
            "incomplete r-nacos credentials"
        );
        let remote = match setting("AGENT_NACOS_URL") {
            Ok(url) => Some(Remote::new(&url, username.zip(password))?),
            Err(_) => {
                ensure!(
                    username.is_none(),
                    "r-nacos credentials require AGENT_NACOS_URL"
                );
                None
            }
        };
        let models_data_id = setting("AGENT_NACOS_MODELS_DATA_ID").ok();
        if models_data_id.is_some() {
            ensure!(
                setting("AGENT_NACOS_USERNAME").is_ok(),
                "the managed model catalog requires authenticated r-nacos"
            );
        }
        if let Some(data_id) = &models_data_id {
            ensure!(
                remote.is_some(),
                "Agent model catalog requires AGENT_NACOS_URL"
            );
            ensure!(
                data_id.len() <= 128
                    && data_id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
                "invalid AGENT_NACOS_MODELS_DATA_ID"
            );
        }
        Ok(Self {
            remote,
            models_data_id,
            channels: std::array::from_fn(|_| watch::channel(None).0),
        })
    }

    pub async fn model_catalog(&self) -> Option<Arc<str>> {
        let (Some(remote), Some(data_id)) = (&self.remote, &self.models_data_id) else {
            return None;
        };
        match remote.read(data_id).await {
            Ok(Some(config)) => Some(config),
            _ => {
                tracing::warn!("r-nacos model catalog unavailable at startup");
                None
            }
        }
    }

    pub fn model_catalog_source(&self) -> Option<String> {
        let remote = self.remote.as_ref()?;
        let data_id = self.models_data_id.as_ref()?;
        Some(crate::auth::fingerprint(format!(
            "{}:{data_id}",
            remote.api
        )))
    }

    pub fn enabled(&self) -> bool {
        self.remote.is_some()
    }

    pub fn model_updates(&self) -> impl Stream<Item = Result<Arc<str>>> + '_ {
        stream! {
            let (Some(remote), Some(data_id)) = (&self.remote, &self.models_data_id) else {
                std::future::pending::<()>().await;
                return;
            };
            // Read credentials directly. The SDK cache only handles the non-secret topics.
            let mut timer = tokio::time::interval(Duration::from_secs(10));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                match remote.read(data_id).await {
                    Ok(Some(raw)) => yield Ok(raw),
                    Ok(None) => {},
                    Err(error) => yield Err(error),
                }
            }
        }
    }

    pub async fn subscribe(&self) {
        if let Some(remote) = &self.remote {
            let refresh = async {
                if let Some(identity) = &remote.identity {
                    identity.refresh().await;
                }
                std::future::pending::<()>().await;
            };
            tokio::join!(self.subscribe_sdk(remote), refresh);
        }
        std::future::pending().await
    }

    async fn subscribe_sdk(&self, remote: &Remote) {
        if let Some((address, port)) = &remote.sdk {
            let mut backoff = Duration::from_secs(2);
            loop {
                let props = ClientProps::new()
                    .server_addr(address)
                    .remote_grpc_port(*port)
                    .namespace(&remote.namespace)
                    .app_name("psi-agent-worker")
                    .cache_kind(CacheKind::None)
                    .env_first(false);
                let mut builder = ConfigServiceBuilder::new(props);
                if let Some(identity) = &remote.identity {
                    builder = builder.with_auth_plugin(identity.clone());
                }
                if let Ok(service) = builder.build().await {
                    for topic in TOPICS {
                        let listener = Arc::new(Listener {
                            namespace: remote.namespace.clone(),
                            topic,
                            sender: self.channels[topic as usize].clone(),
                        });
                        if service
                            .add_listener(topic.data_id().into(), GROUP.into(), listener.clone())
                            .await
                            .is_err()
                        {
                            tracing::warn!(
                                data_id = topic.data_id(),
                                "r-nacos listener could not be registered"
                            );
                        } else if let Ok(initial) = service
                            .get_config(topic.data_id().into(), GROUP.into())
                            .await
                        {
                            listener.notify(initial);
                        }
                    }
                    // The SDK owns the gRPC connection and restores listeners after reconnecting.
                    let _service = service;
                    std::future::pending::<()>().await;
                }
                tracing::warn!("r-nacos SDK unavailable; continuing with configuration reads");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
        std::future::pending().await
    }

    pub fn updates(&self, topic: Topic) -> impl Stream<Item = Result<Arc<str>>> + '_ {
        stream! {
            let Some(remote) = &self.remote else {
                std::future::pending::<()>().await;
                return;
            };
            let mut notices = self.channels[topic as usize].subscribe();
            let initial = notices.borrow_and_update().clone();
            if let Some(initial) = initial {
                yield Ok(initial);
            }
            let jitter = u64::from(Uuid::new_v4().as_bytes()[0]) * 23;
            let mut timer = tokio::time::interval(Duration::from_secs(30) + Duration::from_millis(jitter));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = timer.tick() => match remote.read(topic.data_id()).await {
                        Ok(Some(raw)) => yield Ok(raw),
                        Ok(None) => {},
                        Err(error) => yield Err(error),
                    },
                    Ok(()) = notices.changed() => {
                        let content = notices.borrow_and_update().clone();
                        if let Some(content) = content {
                            yield Ok(content);
                        }
                    },
                }
            }
        }
    }
}

impl Remote {
    fn new(raw: &str, credentials: Option<(String, String)>) -> Result<Self> {
        let mut api = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid AGENT_NACOS_URL"))?;
        ensure!(
            matches!(api.scheme(), "http" | "https")
                && api.host().is_some()
                && api.username().is_empty()
                && api.password().is_none(),
            "invalid AGENT_NACOS_URL"
        );
        let namespace = setting("AGENT_NACOS_NAMESPACE").unwrap_or_else(|_| "dev".into());
        ensure!(
            namespace.len() <= 128
                && namespace
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
            "invalid AGENT_NACOS_NAMESPACE"
        );
        let sdk = if api.scheme() == "http" {
            let port = api
                .port_or_known_default()
                .context("missing r-nacos HTTP port")?;
            let grpc_port = match setting("AGENT_NACOS_GRPC_PORT") {
                Ok(value) => value.parse::<u16>().ok().filter(|port| *port != 0),
                Err(_) => port.checked_add(1_000),
            }
            .context("invalid r-nacos gRPC port")?;
            Some((
                format!("{}:{port}", api.host().expect("validated URL host")),
                grpc_port,
            ))
        } else {
            None
        };
        api.set_path("/nacos/v1/cs/configs");
        api.set_query(None);
        api.set_fragment(None);
        api.query_pairs_mut()
            .append_pair("group", GROUP)
            .append_pair("tenant", &namespace);
        let http = transport::client_builder()
            .timeout(Duration::from_secs(5))
            .build()?;
        let identity = credentials.map(|(username, password)| {
            let mut login = api.clone();
            login.set_query(None);
            login.set_path("/nacos/v1/auth/login");
            Arc::new(Identity {
                http: http.clone(),
                login,
                username,
                password,
                token: RwLock::new(None),
                next_login: Mutex::new(Instant::now()),
            })
        });
        Ok(Self {
            api,
            namespace,
            sdk,
            http,
            identity,
        })
    }

    async fn read(&self, data_id: &str) -> Result<Option<Arc<str>>> {
        let mut url = self.api.clone();
        url.query_pairs_mut().append_pair("dataId", data_id);
        let mut request = self.http.get(url);
        let token = match &self.identity {
            Some(identity) => Some(identity.access().await?),
            None => None,
        };
        if let Some(token) = &token {
            request = request.header("accessToken", token.clone());
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("configuration request failed"))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) && let (Some(identity), Some(token)) = (&self.identity, token)
        {
            identity.reject(token).await;
        }
        ensure!(
            response.status().is_success(),
            "configuration service refused request"
        );
        let mut raw = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("configuration response interrupted"))?
        {
            ensure!(
                chunk.len() <= MAX_CONFIG_BYTES - raw.len(),
                "configuration response too large"
            );
            raw.extend_from_slice(&chunk);
        }
        Ok(Some(Arc::from(String::from_utf8(raw).map_err(|_| {
            anyhow::anyhow!("configuration is not UTF-8")
        })?)))
    }
}

struct Listener {
    namespace: String,
    topic: Topic,
    sender: watch::Sender<Option<Arc<str>>>,
}

impl ConfigChangeListener for Listener {
    fn notify(&self, response: ConfigResponse) {
        if response.namespace() == &self.namespace
            && response.group() == GROUP
            && response.data_id() == self.topic.data_id()
        {
            if response.content().len() <= MAX_CONFIG_BYTES {
                self.sender
                    .send_replace(Some(Arc::from(response.content().as_str())));
            } else {
                tracing::warn!(
                    data_id = self.topic.data_id(),
                    "configuration notification too large"
                );
            }
        }
    }
}

struct Identity {
    http: Client,
    login: Url,
    username: String,
    password: String,
    token: RwLock<Option<Token>>,
    next_login: Mutex<Instant>,
}

struct Token {
    value: HeaderValue,
    expires: Instant,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    access_token: String,
    token_ttl: u64,
}

impl Identity {
    async fn refresh(&self) {
        // The SDK's fixed login cadence can exceed the lifetime of a config token.
        loop {
            let _ = self.access().await;
            let next = *self.next_login.lock().await;
            tokio::time::sleep_until(next.max(Instant::now() + Duration::from_millis(100)).into())
                .await;
        }
    }

    fn current(&self) -> Option<HeaderValue> {
        self.token
            .read()
            .unwrap()
            .as_ref()
            .filter(|token| token.expires > Instant::now())
            .map(|token| token.value.clone())
    }

    async fn reject(&self, rejected: HeaderValue) {
        let mut next_login = self.next_login.lock().await;
        let mut token = self.token.write().unwrap();
        if token.as_ref().is_some_and(|token| token.value == rejected) {
            *token = None;
            *next_login = Instant::now();
        }
    }

    async fn access(&self) -> Result<HeaderValue> {
        let mut next_login = self.next_login.lock().await;
        if Instant::now() >= *next_login {
            *next_login = Instant::now() + Duration::from_secs(2);
            if let Ok((token, refresh)) = self.login().await {
                *self.token.write().unwrap() = Some(token);
                *next_login = refresh;
            }
        }
        self.current().context("r-nacos read identity unavailable")
    }

    async fn login(&self) -> Result<(Token, Instant)> {
        let start = Instant::now();
        let response = self
            .http
            .post(self.login.clone())
            .form(&[("username", &self.username), ("password", &self.password)])
            .send()
            .await?;
        ensure!(response.status().is_success(), "r-nacos login refused");
        let result: Login = serde_json::from_value(transport::json_body(response, 8192).await?)?;
        ensure!(
            !result.access_token.is_empty() && result.token_ttl > 0,
            "invalid r-nacos login response"
        );
        let mut value = HeaderValue::from_str(&result.access_token)?;
        value.set_sensitive(true);
        let lifetime = Duration::from_secs(result.token_ttl.min(86_400));
        Ok((
            Token {
                value,
                expires: start + lifetime,
            },
            start + lifetime / 2,
        ))
    }
}

#[tonic::async_trait]
impl AuthPlugin for Identity {
    async fn login(&self, _: Arc<Vec<String>>, _: Arc<AuthContext>) {
        let _ = self.access().await;
    }

    fn get_login_identity(&self, _: RequestResource) -> LoginIdentityContext {
        let context = LoginIdentityContext::default();
        if let Some(token) = self
            .current()
            .and_then(|value| value.to_str().ok().map(str::to_owned))
        {
            context.add_context("accessToken", token)
        } else {
            context
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires two publications in a disposable r-nacos namespace"]
    async fn sdk_delivers_updates_for_the_configured_namespace() {
        let feed = Feed::load().unwrap();
        let remote = feed.remote.as_ref().unwrap();
        assert!(remote.namespace.starts_with("psi-agent-test-"));
        let mut changes = feed.channels[Topic::Quotas as usize].subscribe();
        let observed = async {
            changes.changed().await.unwrap();
            assert!(
                changes
                    .borrow_and_update()
                    .as_ref()
                    .is_some_and(|raw| raw.contains("revision=1\n"))
            );
            eprintln!("r-nacos SDK listener ready");
            changes.changed().await.unwrap();
            assert!(
                changes
                    .borrow_and_update()
                    .as_ref()
                    .is_some_and(|raw| raw.contains("revision=2\n"))
            );
        };
        tokio::select! {
            _ = feed.subscribe() => panic!("r-nacos subscription stopped"),
            result = tokio::time::timeout(Duration::from_secs(20), observed) => result.unwrap(),
        }
    }

    #[tokio::test]
    #[ignore = "requires the configured r-nacos model catalog and an empty local model key"]
    async fn remote_model_catalog_can_start_without_a_key() {
        let feed = Feed::load().unwrap();
        let catalog = feed.model_catalog().await.unwrap();
        let models = crate::model::Models::load(Some(&catalog)).unwrap();
        let targets: serde_json::Value = serde_json::from_str(&catalog).unwrap();
        for target in
            std::iter::once(&targets["primary"]).chain(targets["fallbacks"].as_array().unwrap())
        {
            for org in target["organizations"].as_array().unwrap() {
                let org = Uuid::parse_str(org.as_str().unwrap()).unwrap();
                assert!(!models.configured(org));
            }
        }
    }
}
