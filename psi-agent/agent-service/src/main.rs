mod api;
mod auth;
mod business;
mod calendars;
mod capacity;
mod configuration;
mod context_cache;
mod db;
mod deletion;
mod error;
mod evidence_review;
mod gateway;
mod history;
mod lifecycle;
mod model;
mod policy;
mod purchase;
mod queue;
mod quotas;
mod recall;
mod redis_transport;
mod runtime;
mod tool_client;
mod tool_ledger;
mod transport;
mod turn;
mod vault;
mod worker;

use anyhow::{Context, Result};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::time::Duration;

mod rpc {
    #![allow(dead_code)]
    tonic::include_proto!("account.v1");
}

fn setting(key: &str) -> Result<String> {
    std::env::var(key)
        .ok()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing {key}"))
}

async fn pool(key: &str, max: u32) -> Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(max)
        .acquire_time_level(log::LevelFilter::Debug)
        .acquire_timeout(Duration::from_secs(3))
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("set statement_timeout='5s'")
                    .execute(&mut *conn)
                    .await?;
                sqlx::query("set lock_timeout='2s'")
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&setting(key)?)
        .await?)
}

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let command = std::env::args().nth(1);
    if matches!(command.as_deref(), Some("api" | "worker")) {
        queue::configure()?;
    }
    match command.as_deref() {
        Some("migrate") => {
            sqlx::migrate!("./migrations")
                .run(&pool("AGENT_DATABASE_URL", 1).await?)
                .await?;
            sqlx::migrate!("./vault")
                .run(&pool("AGENT_VAULT_DATABASE_URL", 1).await?)
                .await?;
        }
        Some("replay-deletions") => {
            let required = setting("AGENT_DELETE_ARCHIVE_REQUIRED_SEQ")?.parse()?;
            let id = deletion::restore_id()?.unwrap_or_else(uuid::Uuid::new_v4);
            let count = deletion::replay(
                &pool("AGENT_DATABASE_URL", 1).await?,
                &pool("AGENT_VAULT_DATABASE_URL", 2).await?,
                id,
                required,
            )
            .await?;
            tracing::info!(restore_id = %id, last_seq = count, "agent deletion archive replayed");
        }
        Some("api") => api::serve().await?,
        Some("worker") => worker::serve().await?,
        Some("gateway") => gateway::serve().await?,
        _ => anyhow::bail!("usage: psi-agent-service migrate|replay-deletions|api|worker|gateway"),
    }
    Ok(())
}
