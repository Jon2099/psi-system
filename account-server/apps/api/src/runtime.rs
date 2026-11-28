use anyhow::{Context, Result};
use nacos_sdk::api::{
    config::{ConfigChangeListener, ConfigResponse, ConfigService, ConfigServiceBuilder},
    props::ClientProps,
};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};

const GROUP: &str = "PSI_ACCOUNT";
const DATA_ID: &str = "api.runtime.toml";
const BASELINE: &str = include_str!("../../../config/default.toml");

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    schema_version: u32,
    pub revision: u64,
    pub login_window_secs: i32,
    pub login_source: i32,
    pub login_source_name: i32,
    pub login_name: i32,
    pub rate_lock_timeout_ms: u32,
}

impl Settings {
    fn parse(content: &str) -> Result<Self> {
        anyhow::ensure!(content.len() <= 4096, "account runtime config too large");
        let value: Self =
            toml::from_str(content).map_err(|_| anyhow::anyhow!("invalid account runtime TOML"))?;
        anyhow::ensure!(
            value.schema_version == 1
                && value.revision > 0
                && (1..=86400).contains(&value.login_window_secs)
                && (100..=2000).contains(&value.rate_lock_timeout_ms)
                && (1..=10000).contains(&value.login_source)
                && (1..=1000).contains(&value.login_source_name)
                && (1..=10000).contains(&value.login_name)
                && value.login_name >= value.login_source_name
                && value.login_source >= value.login_source_name,
            "invalid account runtime parameters"
        );
        Ok(value)
    }

    pub fn limits(&self) -> [i32; 3] {
        [self.login_source, self.login_source_name, self.login_name]
    }
}

#[derive(Deserialize, Serialize)]
struct Saved {
    namespace: String,
    group: String,
    data_id: String,
    content: String,
}

pub struct Runtime {
    inner: RwLock<Settings>,
    namespace: String,
    address: Option<String>,
    cache: Option<PathBuf>,
}

impl Runtime {
    pub fn load() -> Result<Arc<Self>> {
        let address = env::var("ACCOUNT_NACOS_ADDR")
            .ok()
            .filter(|address| !address.is_empty());
        if address.is_some() {
            for key in ["ACCOUNT_NACOS_USERNAME", "ACCOUNT_NACOS_PASSWORD"] {
                anyhow::ensure!(
                    env::var(key).is_ok_and(|value| !value.trim().is_empty()),
                    "{key} required when r-nacos is enabled"
                );
            }
        }
        let namespace = crate::env_default("ACCOUNT_NACOS_NAMESPACE", "dev");
        anyhow::ensure!(
            crate::client::identifier(&namespace),
            "invalid r-nacos namespace ID"
        );
        let cache = address
            .as_ref()
            .and_then(|_| env::var("ACCOUNT_RUNTIME_CACHE").ok())
            .map(PathBuf::from);
        let baseline = match env::var("ACCOUNT_RUNTIME_BASELINE") {
            Ok(path) => fs::read_to_string(path).context("read account runtime baseline")?,
            Err(_) => BASELINE.to_owned(),
        };
        let baseline = Settings::parse(&baseline)?;
        let env_number = |key, fallback: i32| -> Result<i32> {
            env::var(key).map_or(Ok(fallback), |raw| {
                raw.parse().with_context(|| format!("invalid {key}"))
            })
        };
        let settings = Settings {
            login_window_secs: env_number(
                "ACCOUNT_RATE_WINDOW_SECONDS",
                baseline.login_window_secs,
            )?,
            login_source: env_number("ACCOUNT_RATE_SOURCE", baseline.login_source)?,
            login_source_name: env_number("ACCOUNT_RATE_SOURCE_LOGIN", baseline.login_source_name)?,
            login_name: env_number("ACCOUNT_RATE_LOGIN", baseline.login_name)?,
            ..baseline
        };
        Settings::parse(&toml::to_string(&settings)?)?;
        let instance = Arc::new(Self {
            inner: RwLock::new(settings),
            namespace,
            address,
            cache,
        });
        if let Some(path) = &instance.cache {
            match fs::read_to_string(path) {
                Ok(saved) => match toml::from_str::<Saved>(&saved) {
                    Ok(saved)
                        if saved.namespace == instance.namespace
                            && saved.group == GROUP
                            && saved.data_id == DATA_ID =>
                    {
                        instance.apply(&saved.content, "local_cache");
                    }
                    _ => tracing::warn!("account runtime cache rejected"),
                },
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!("account runtime cache unavailable")
                }
                _ => {}
            }
        }
        Ok(instance)
    }

    pub fn get(&self) -> Settings {
        *self.inner.read().expect("runtime config lock")
    }

    fn apply(&self, content: &str, source: &str) {
        let Ok(candidate) = Settings::parse(content) else {
            tracing::warn!(source, "account runtime config rejected");
            return;
        };
        let mut current = self.inner.write().expect("runtime config lock");
        if candidate.revision < current.revision || candidate == *current {
            return;
        }
        if candidate.revision == current.revision
            || candidate.login_window_secs != current.login_window_secs
        {
            tracing::warn!(
                source,
                revision = candidate.revision,
                "account runtime revision or fixed window conflict"
            );
            return;
        }
        *current = candidate;
        if source != "local_cache"
            && let Some(path) = &self.cache
        {
            let saved = Saved {
                namespace: self.namespace.clone(),
                group: GROUP.into(),
                data_id: DATA_ID.into(),
                content: content.into(),
            };
            let result = (|| -> Result<()> {
                let temporary = path.with_extension("tmp");
                fs::write(&temporary, toml::to_string(&saved)?)?;
                fs::rename(temporary, path)?;
                Ok(())
            })();
            if result.is_err() {
                tracing::warn!("cannot persist account runtime snapshot");
            }
        }
        tracing::info!(
            source,
            revision = candidate.revision,
            "account runtime config applied"
        );
    }

    async fn connect(self: &Arc<Self>, address: &str) -> Result<ConfigService> {
        let mut props = ClientProps::new()
            .server_addr(address)
            .namespace(&self.namespace)
            .app_name("account-api")
            .env_first(false);
        let username = env::var("ACCOUNT_NACOS_USERNAME").ok();
        if let Some(username) = &username {
            props = props
                .auth_username(username)
                .auth_password(env::var("ACCOUNT_NACOS_PASSWORD")?);
        }
        let mut builder = ConfigServiceBuilder::new(props);
        if username.is_some() {
            builder = builder.enable_auth_plugin_http();
        }
        let service = builder.build().await?;
        service
            .add_listener(
                DATA_ID.into(),
                GROUP.into(),
                Arc::new(ChangeListener(self.clone())),
            )
            .await?;
        if let Ok(latest) = service.get_config(DATA_ID.into(), GROUP.into()).await {
            self.receive(latest);
        }
        Ok(service)
    }

    pub async fn start(self: &Arc<Self>) {
        let Some(address) = &self.address else {
            return;
        };
        let first = tokio::time::timeout(Duration::from_secs(4), self.connect(address)).await;
        let Ok(Ok(service)) = first else {
            let state = self.clone();
            tracing::warn!("r-nacos unavailable; using account runtime baseline or snapshot");
            tokio::spawn(async move {
                let mut retry = 2;
                let address = state.address.as_deref().expect("r-nacos enabled");
                loop {
                    tokio::time::sleep(Duration::from_secs(retry)).await;
                    if let Ok(Ok(service)) =
                        tokio::time::timeout(Duration::from_secs(10), state.connect(address)).await
                    {
                        state.keep(service).await;
                        break;
                    }
                    retry = (retry * 2).min(30);
                }
            });
            return;
        };
        tokio::spawn(self.clone().keep(service));
    }

    async fn keep(self: Arc<Self>, _service: ConfigService) {
        // The SDK keeps a long-lived connection and reconciles subscriptions on reconnect.
        crate::shutdown().await;
    }

    fn receive(&self, response: ConfigResponse) {
        if response.namespace() == &self.namespace
            && response.group() == GROUP
            && response.data_id() == DATA_ID
        {
            self.apply(response.content(), "r-nacos");
        }
    }
}

struct ChangeListener(Arc<Runtime>);

impl ConfigChangeListener for ChangeListener {
    fn notify(&self, config: ConfigResponse) {
        self.0.receive(config);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_preserves_last_valid_revision() {
        let initial = Settings::parse(BASELINE).unwrap();
        let runtime = Runtime {
            inner: RwLock::new(initial),
            namespace: "dev".into(),
            address: None,
            cache: None,
        };
        let mut candidate = Settings {
            revision: initial.revision + 1,
            ..initial
        };
        candidate.login_source_name = initial.login_source_name + 1;
        runtime.apply(&toml::to_string(&candidate).unwrap(), "test");
        assert_eq!(runtime.get().login_source_name, candidate.login_source_name);
        runtime.apply(BASELINE, "test");
        candidate.login_window_secs += 1;
        runtime.apply(&toml::to_string(&candidate).unwrap(), "test");
        assert_eq!(runtime.get().login_window_secs, initial.login_window_secs);
        assert_eq!(runtime.get().revision, candidate.revision);
    }
}
