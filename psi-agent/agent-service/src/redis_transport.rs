use anyhow::{Result, ensure};
use redis::{Cmd, aio::MultiplexedConnection};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

const TIMEOUT: Duration = Duration::from_millis(45);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);

pub fn namespace() -> Result<String> {
    let tag = crate::setting("AGENT_REDIS_NAMESPACE")?;
    ensure!(
        (1..=40).contains(&tag.len())
            && tag
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_'),
        "invalid Agent Redis namespace"
    );
    Ok(tag)
}

pub struct Commands {
    pub client: redis::Client,
    connection: Mutex<Connection>,
    slots: Semaphore,
}

#[derive(Default)]
struct Connection {
    socket: Option<Arc<MultiplexedConnection>>,
    retry_after: Option<Instant>,
}

impl Commands {
    pub fn open(url: &str) -> Result<Self> {
        let parsed =
            reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid Agent Redis URL"))?;
        let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        ensure!(
            parsed.fragment().is_none()
                && parsed.host().is_some()
                && (parsed.scheme() == "rediss" || parsed.scheme() == "redis" && loopback),
            "Agent Redis requires TLS for a remote connection"
        );
        let client = if parsed.scheme() == "rediss"
            && let Ok(path) = crate::setting("AGENT_REDIS_CA_FILE")
        {
            redis::Client::build_with_tls(
                url,
                redis::TlsCertificates {
                    client_tls: None,
                    root_cert: Some(std::fs::read(path)?),
                },
            )
        } else {
            redis::Client::open(url)
        }
        .map_err(|_| anyhow::anyhow!("invalid Agent Redis connection"))?;
        Ok(Self {
            client,
            connection: Mutex::new(Connection::default()),
            slots: Semaphore::new(8),
        })
    }

    pub async fn query<T: redis::FromRedisValue>(&self, command: Cmd) -> Option<T> {
        let _permit = self.slots.try_acquire().ok()?;
        for retry in [true, false] {
            let active = match tokio::time::timeout(CONNECT_TIMEOUT, self.socket()).await {
                Ok(Ok(socket)) => socket?,
                Ok(Err(error)) => return self.unavailable("connect", Some(error.kind()), None),
                Err(_) => return self.unavailable("connect", None, None),
            };
            let mut socket = (*active).clone();
            match tokio::time::timeout(TIMEOUT, command.query_async(&mut socket)).await {
                Ok(Ok(value)) => return Some(value),
                Ok(Err(error)) if retry && error.is_io_error() => self.discard(Some(&active), None),
                Ok(Err(error)) => {
                    return self.unavailable("command", Some(error.kind()), Some(&active));
                }
                Err(_) => return self.unavailable("command", None, Some(&active)),
            }
        }
        None
    }

    async fn socket(&self) -> redis::RedisResult<Option<Arc<MultiplexedConnection>>> {
        let mut state = self.connection.lock().await;
        if state
            .retry_after
            .is_some_and(|retry| retry > Instant::now())
        {
            return Ok(None);
        }
        if let Some(socket) = &state.socket {
            return Ok(Some(socket.clone()));
        }
        let socket = Arc::new(self.client.get_multiplexed_async_connection().await?);
        state.socket = Some(socket.clone());
        Ok(Some(socket))
    }

    fn discard(&self, failed: Option<&Arc<MultiplexedConnection>>, retry_after: Option<Instant>) {
        if let Ok(mut state) = self.connection.try_lock()
            && match (state.socket.as_ref(), failed) {
                (Some(current), Some(failed)) => Arc::ptr_eq(current, failed),
                (None, None) => true,
                _ => false,
            }
        {
            state.socket = None;
            state.retry_after = retry_after;
        }
    }

    fn unavailable<T>(
        &self,
        phase: &'static str,
        kind: Option<redis::ErrorKind>,
        failed: Option<&Arc<MultiplexedConnection>>,
    ) -> Option<T> {
        self.discard(failed, Some(Instant::now() + Duration::from_secs(2)));
        tracing::debug!(phase, ?kind, "agent Redis commands temporarily unavailable");
        None
    }
}
