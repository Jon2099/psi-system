use crate::redis_transport::{Commands, namespace};
use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use sqlx::{PgConnection, postgres::PgListener};
use std::{sync::OnceLock, time::Duration};
use tokio::sync::{Mutex, Notify, mpsc};

const CHANNEL: &str = "psi_agent_work_ready";

enum WakeMode {
    Poll,
    Postgres,
    Redis(Box<RedisWake>),
}

struct RedisWake {
    commands: Commands,
    channel: String,
    signal: mpsc::Sender<()>,
    signals: Mutex<Option<mpsc::Receiver<()>>>,
}

static MODE: OnceLock<WakeMode> = OnceLock::new();

pub fn scan_interval() -> Duration {
    match MODE.get() {
        Some(WakeMode::Postgres | WakeMode::Redis(_)) => Duration::from_secs(2),
        _ => Duration::from_millis(300),
    }
}

pub fn configure() -> Result<()> {
    let postgres = std::env::var("AGENT_QUEUE_NOTIFY").as_deref() == Ok("true");
    let mode = if let Ok(url) = crate::setting("AGENT_REDIS_QUEUE_URL") {
        ensure!(!postgres, "choose one Agent queue notification transport");
        let (signal, signals) = mpsc::channel(1);
        WakeMode::Redis(Box::new(RedisWake {
            commands: Commands::open(&url)?,
            channel: format!("psi-agent:{}:queue:ready", namespace()?),
            signal,
            signals: Mutex::new(Some(signals)),
        }))
    } else if postgres {
        WakeMode::Postgres
    } else {
        WakeMode::Poll
    };
    ensure!(MODE.set(mode).is_ok(), "Agent queue already configured");
    Ok(())
}

pub async fn notify(db: &mut PgConnection) -> sqlx::Result<()> {
    if matches!(MODE.get(), Some(WakeMode::Postgres)) {
        sqlx::query("select pg_notify($1,'')")
            .bind(CHANNEL)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Redis wake-ups are queued only after the authoritative transaction commits.
pub fn publish() {
    if let Some(WakeMode::Redis(redis)) = MODE.get() {
        redis.signal.try_send(()).ok();
    }
}

pub fn publishes_signals() -> bool {
    matches!(MODE.get(), Some(WakeMode::Redis(_)))
}

pub fn listens_for_signals() -> bool {
    matches!(MODE.get(), Some(WakeMode::Postgres | WakeMode::Redis(_)))
}

pub async fn publish_signals() -> Result<()> {
    let Some(WakeMode::Redis(redis)) = MODE.get() else {
        return Ok(());
    };
    let mut receiver = redis
        .signals
        .lock()
        .await
        .take()
        .context("Redis publisher already started")?;
    while receiver.recv().await.is_some() {
        let mut command = redis::cmd("PUBLISH");
        command.arg(&redis.channel).arg(b"".as_slice());
        redis.commands.query::<u32>(command).await;
    }
    bail!("Agent Redis queue signal channel closed")
}

pub async fn listen(wake: &Notify) -> Result<()> {
    match MODE.get() {
        Some(WakeMode::Postgres) => listen_postgres(wake).await,
        Some(WakeMode::Redis(redis)) => listen_redis(wake, redis).await,
        _ => Ok(()),
    }
}

async fn listen_postgres(wake: &Notify) -> Result<()> {
    let url = crate::setting("AGENT_DATABASE_URL")?;
    loop {
        if let Ok(Ok(mut listener)) =
            tokio::time::timeout(Duration::from_secs(3), subscribe(&url)).await
        {
            wake.notify_one();
            while listener.try_recv().await.is_ok() {
                // This also requests a scan after SQLx reconnects and restores the subscription.
                wake.notify_one();
            }
        }
        tracing::warn!("agent queue notifications temporarily unavailable");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn subscribe(url: &str) -> sqlx::Result<PgListener> {
    let mut listener = PgListener::connect(url).await?;
    listener.listen(CHANNEL).await?;
    Ok(listener)
}

async fn listen_redis(wake: &Notify, redis: &RedisWake) -> ! {
    loop {
        let subscription = tokio::time::timeout(Duration::from_secs(2), async {
            let mut listener = redis.commands.client.get_async_pubsub().await?;
            listener.subscribe(&redis.channel).await?;
            Ok::<_, redis::RedisError>(listener)
        })
        .await;
        if let Ok(Ok(mut listener)) = subscription {
            wake.notify_one();
            let mut messages = listener.on_message();
            while let Some(message) = messages.next().await {
                if message.get_payload_bytes().is_empty() {
                    wake.notify_one();
                }
            }
        }
        tracing::debug!("agent Redis queue listener reconnecting");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
