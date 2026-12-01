use anyhow::{Context, Result};
use psi_grpc::Accounts;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{env, fs, time::Duration};

fn setting(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("{name} is required"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let db_options: PgConnectOptions = setting("DATABASE_URL")?.parse()?;
    let mcp_address = env::var("PSI_MCP_ADDR").ok();
    let db = PgPoolOptions::new()
        .max_connections(if mcp_address.is_some() { 8 } else { 10 })
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(db_options.clone().application_name("psi-api"))
        .await?;
    let accounts = Accounts::connect(
        setting("ACCOUNT_GRPC_URL")?,
        setting("ACCOUNT_ISSUER")?,
        fs::read(setting("ACCOUNT_CA_FILE")?)?,
        fs::read(setting("PSI_CERT_FILE")?)?,
        fs::read(setting("PSI_KEY_FILE")?)?,
    )?;
    let cursor_key = fs::read(setting("PSI_CURSOR_KEY_FILE")?)?;
    let clock = psi_clock::Clock::load()?;
    let sampling_db = db.clone();
    let sampling_clock = clock.clone();
    let sample = async {
        sampling_clock.run(&sampling_db, shutdown()).await;
        Ok::<(), anyhow::Error>(())
    };
    let counters = psi_observability::HttpMetrics::default();
    let app = psi_http::router_with_metrics(
        db.clone(),
        accounts.clone(),
        cursor_key.clone(),
        counters.clone(),
        clock.clone(),
    )?;
    let metrics_db = db.clone();
    let metrics_clock = clock.clone();
    let metrics = async {
        if let Ok(address) = env::var("PSI_METRICS_ADDR") {
            psi_observability::serve(
                address.parse()?,
                metrics_db,
                Some(counters),
                None,
                metrics_clock,
                shutdown(),
            )
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let mcp_clock = clock.clone();
    let mcp = async move {
        if let Some(address) = mcp_address {
            let mcp_db = PgPoolOptions::new()
                .max_connections(2)
                .acquire_timeout(Duration::from_secs(3))
                .connect_lazy_with(db_options.application_name("psi-mcp"));
            psi_http::mcp::Listener {
                address: address.parse()?,
                ca: fs::read(setting("PSI_MCP_CA_FILE")?)?,
                certificate: fs::read(setting("PSI_MCP_CERT_FILE")?)?,
                key: fs::read(setting("PSI_MCP_KEY_FILE")?)?,
                allowed_hosts: env::var("PSI_MCP_ALLOWED_HOSTS")
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
            }
            .serve(mcp_db, accounts, cursor_key, mcp_clock, shutdown())
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let address = env::var("PSI_HTTP_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let socket = tokio::net::TcpListener::bind(address).await?;
    let http = async {
        axum::serve(socket, app)
            .with_graceful_shutdown(shutdown())
            .await?;
        Ok::<(), anyhow::Error>(())
    };
    let ops_db = db.clone();
    let ops_clock = clock.clone();
    let ops = async move {
        if let Ok(address) = env::var("PSI_OPS_ADDR") {
            let listener = psi_grpc::dead_letter::Listener {
                address: address.parse()?,
                ca: fs::read(setting("PSI_OPS_CA_FILE")?)?,
                cert: fs::read(setting("PSI_OPS_CERT_FILE")?)?,
                key: fs::read(setting("PSI_OPS_KEY_FILE")?)?,
                grants_json: fs::read(setting("PSI_OPS_GRANTS_FILE")?)?,
            };
            let pool = match env::var("PSI_OPS_DATABASE_URL") {
                Ok(url) => PgPoolOptions::new()
                    .max_connections(2)
                    .acquire_timeout(Duration::from_secs(3))
                    .connect_lazy_with(
                        url.parse::<PgConnectOptions>()?.application_name("psi-ops"),
                    ),
                Err(_) => ops_db,
            };
            listener.serve(pool, ops_clock, shutdown()).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    let grpc = async move {
        if let Ok(address) = env::var("PSI_GRPC_ADDR") {
            let listener = psi_grpc::inbox::Listener {
                address: address.parse()?,
                ca: fs::read(
                    env::var("PSI_GRPC_CA_FILE").or_else(|_| setting("FINANCE_CA_FILE"))?,
                )?,
                cert: fs::read(setting("PSI_GRPC_CERT_FILE")?)?,
                key: fs::read(setting("PSI_GRPC_KEY_FILE")?)?,
                organizations: env::var("PSI_FINANCE_ORGS")
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::parse)
                    .collect::<Result<_, _>>()?,
            };
            listener.serve(db, clock, shutdown()).await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::try_join!(http, grpc, mcp, metrics, ops, sample)?;

    Ok(())
}

#[cfg(unix)]
async fn shutdown() {
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM");
    tokio::select! { _ = terminate.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
}

#[cfg(not(unix))]
async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}
