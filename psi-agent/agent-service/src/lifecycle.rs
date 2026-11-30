use anyhow::{Context, Result, bail};
use std::time::Duration;

pub const DRAIN_LIMIT: Duration = Duration::from_secs(20);

pub fn unexpected(task: &str, result: Result<()>) -> Result<()> {
    result.with_context(|| format!("Agent {task} failed"))?;
    bail!("Agent {task} stopped unexpectedly")
}

#[cfg(unix)]
pub async fn termination() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = term.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => result,
    }
}

#[cfg(not(unix))]
pub async fn termination() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}
