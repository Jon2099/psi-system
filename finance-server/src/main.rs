use anyhow::{Context, anyhow, ensure};
use finance_server::{
    App, bootstrap_admin, issue_snapshot_at, migrate, router, run_grpc, run_mcp, run_worker,
    seed_simulation, verify_mode,
};
use finance_server::{
    archive_events, check_balances, prepare_audit_partitions, prune_command_receipts, replay_inbox,
    replay_outbox,
};
use sha2::{Digest, Sha256};
use sqlx::postgres::PgPoolOptions;
use std::{
    collections::{BTreeMap, HashSet},
    env,
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::watch, task::JoinSet};
use tonic::transport::{
    Certificate, Channel, ClientTlsConfig, Endpoint, Identity, ServerTlsConfig,
};
use uuid::Uuid;

fn required(key: &str) -> anyhow::Result<String> {
    env::var(key).with_context(|| format!("{key} is required"))
}

fn workload_tls() -> anyhow::Result<(Certificate, Identity)> {
    let ca = Certificate::from_pem(std::fs::read(required("FINANCE_WORKLOAD_CA")?)?);
    let identity = Identity::from_pem(
        std::fs::read(required("FINANCE_WORKLOAD_CERT")?)?,
        std::fs::read(required("FINANCE_WORKLOAD_KEY")?)?,
    );
    Ok((ca, identity))
}

fn channel(name: &str) -> anyhow::Result<Option<Channel>> {
    let Ok(url) = env::var(name) else {
        return Ok(None);
    };
    ensure!(url.starts_with("https://"), "{name} must use HTTPS");
    let (ca, identity) = workload_tls()?;
    let tls = ClientTlsConfig::new().ca_certificate(ca).identity(identity);
    Ok(Some(
        Endpoint::from_shared(url)?
            .tls_config(tls)?
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .connect_lazy(),
    ))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let mode = env::var("FINANCE_MODE").unwrap_or_else(|_| "standard".into());
    ensure!(
        matches!(mode.as_str(), "standard" | "simulation"),
        "FINANCE_MODE must be standard or simulation"
    );
    let simulation = mode == "simulation";
    let mut args = env::args().skip(1);
    let action = args.next().unwrap_or_else(|| "serve".into());
    let database_setting = match action.as_str() {
        "history-bootstrap" | "history-worker" => "FINANCE_HISTORY_DATABASE_URL",
        _ => "FINANCE_DATABASE_URL",
    };
    let database_url = required(database_setting)?;
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(Duration::from_secs(5));
    let pool = if matches!(action.as_str(), "api" | "serve" | "worker") {
        pool.after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET statement_timeout='15s'")
                    .execute(&mut *conn)
                    .await?;
                sqlx::query("SET lock_timeout='3s'").execute(conn).await?;
                Ok(())
            })
        })
    } else {
        pool
    };
    let db = pool.connect(&database_url).await?;
    if action == "migrate" {
        return migrate(&db, simulation).await;
    }
    verify_mode(&db, simulation).await?;
    match action.as_str() {
        "history-bootstrap" => {
            let slot = args.next().context("expected logical slot name")?;
            let snapshot = args.next().context("expected exported snapshot name")?;
            let lsn = args
                .next()
                .context("expected slot consistent WAL position")?;
            let timeline = args.next().context("expected source timeline")?.parse()?;
            ensure!(
                args.next().is_none(),
                "unexpected finance history arguments"
            );
            println!(
                "{}",
                finance_server::bootstrap_history(&db, &slot, &snapshot, &lsn, timeline).await?
            );
            return Ok(());
        }
        "history-worker" => {
            let once = match args.next().as_deref() {
                None => false,
                Some("--once") => true,
                _ => return Err(anyhow!("unexpected history-worker argument")),
            };
            ensure!(args.next().is_none(), "unexpected history-worker arguments");
            db.close().await;
            return finance_server::consume_history(&database_url, once).await;
        }
        "seed-simulation" => {
            println!("{}", seed_simulation(&db).await?);
            return Ok(());
        }
        "bootstrap-admin" => {
            let org = args.next().context("expected org_id")?.parse()?;
            let issuer = args.next().context("expected issuer")?;
            let subject = args.next().context("expected subject")?.parse()?;
            println!("{}", bootstrap_admin(&db, org, &issuer, subject).await?);
            return Ok(());
        }
        "issue-snapshot" => {
            let org = args.next().context("expected org_id")?.parse()?;
            let cutoff = args.next().map(|value| value.parse()).transpose()?;
            ensure!(args.next().is_none(), "expected at most one cutoff");
            println!("{}", issue_snapshot_at(&db, org, cutoff).await?);
            return Ok(());
        }
        "prepare-audit-partitions" => return prepare_audit_partitions(&db).await,
        "prune-command-receipts" => {
            println!("{}", prune_command_receipts(&db).await?);
            return Ok(());
        }
        "reconcile-trades" => {
            let org = args.next().context("expected org_id")?.parse()?;
            let orgs: HashSet<Uuid> = required("FINANCE_PSI_ORGS")?
                .split_whitespace()
                .map(str::parse)
                .collect::<Result<_, _>>()?;
            ensure!(orgs.contains(&org), "organization outside FINANCE_PSI_ORGS");
            let source = channel("FINANCE_PSI_URL")?.context("FINANCE_PSI_URL is required")?;
            let business = (
                args.next().context("expected business start date")?,
                args.next()
                    .context("expected exclusive business end date")?,
            );
            let financial = (
                args.next().context("expected finance start timestamp")?,
                args.next()
                    .context("expected exclusive finance end timestamp")?,
            );
            ensure!(args.next().is_none(), "unexpected reconciliation arguments");
            println!(
                "{}",
                finance_server::reconcile_trades(&db, source, org, business, financial).await?
            );
            return Ok(());
        }
        "check-balances" => {
            let org = args.next().context("expected org_id")?.parse()?;
            println!("{}", check_balances(&db, org).await?);
            return Ok(());
        }
        "archive-events" => {
            println!("{}", archive_events(&db).await?);
            return Ok(());
        }
        "replay-inbox" | "replay-outbox" => {
            let org = args.next().context("expected org_id")?.parse()?;
            let event = args.next().context("expected event_id")?.parse()?;
            let reason = args.next().context("expected replay reason")?;
            ensure!(args.next().is_none(), "unexpected replay arguments");
            let result = match action.as_str() {
                "replay-inbox" => replay_inbox(&db, org, event, &reason).await?,
                _ => replay_outbox(&db, org, event, &reason).await?,
            };
            println!("{result}");
            return Ok(());
        }
        "serve" | "api" | "worker" => (),
        _ => return Err(anyhow!("unknown command {action}")),
    }
    let account = channel("FINANCE_ACCOUNT_URL")?;
    ensure!(
        simulation || action == "worker" || account.is_some(),
        "FINANCE_ACCOUNT_URL is required"
    );
    let cursor_key = match env::var("FINANCE_CURSOR_KEY") {
        Ok(value) if value.len() >= 32 => Sha256::digest(value).into(),
        Ok(_) => return Err(anyhow!("FINANCE_CURSOR_KEY must have at least 32 bytes")),
        Err(_) if simulation || action == "worker" => {
            Sha256::digest(Uuid::new_v4().as_bytes()).into()
        }
        Err(_) => return Err(anyhow!("FINANCE_CURSOR_KEY is required")),
    };
    let names = env::var("FINANCE_ORGANIZATION_NAMES_JSON").unwrap_or_default();
    let organization_names: BTreeMap<Uuid, String> = if names.trim().is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_str(&names).context("FINANCE_ORGANIZATION_NAMES_JSON")?
    };
    ensure!(
        organization_names.values().all(|name| {
            !name.trim().is_empty()
                && name.chars().count() <= 160
                && !name.chars().any(char::is_control)
        }),
        "FINANCE_ORGANIZATION_NAMES_JSON contains an invalid organization name"
    );
    let app = App {
        db,
        simulation,
        account,
        psi: channel("FINANCE_PSI_URL")?,
        cursor_key,
        organization_names: Arc::new(organization_names),
    };
    let signal = termination()?;
    let (stop, _) = watch::channel(false);
    let mut workers = JoinSet::new();
    if action == "worker" {
        spawn_worker(&mut workers, app, stop.subscribe());
        return supervise(workers, signal, stop).await;
    }
    let address: SocketAddr = env::var("FINANCE_HTTP_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8182".into())
        .parse()?;
    ensure!(
        !simulation || is_loopback(address.ip()),
        "the simulation HTTP listener must use loopback"
    );
    ensure!(
        is_loopback(address.ip())
            || env::var("FINANCE_HTTP_PRIVATE_NETWORK").as_deref() == Ok("true"),
        "non-loopback finance HTTP requires FINANCE_HTTP_PRIVATE_NETWORK=true behind a TLS gateway on an isolated network"
    );
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(addr=%listener.local_addr()?,"finance HTTP listener ready");
    if let Ok(address) = env::var("FINANCE_GRPC_ADDR") {
        let address = address.parse()?;
        let (ca, identity) = workload_tls()?;
        let tls = ServerTlsConfig::new().identity(identity).client_ca_root(ca);
        let orgs: HashSet<Uuid> = required("FINANCE_PSI_ORGS")?
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        let app = app.clone();
        workers.spawn(run_grpc(
            app,
            address,
            tls,
            orgs,
            stopping(stop.subscribe()),
        ));
    }
    if let Ok(address) = env::var("FINANCE_MCP_ADDR") {
        ensure!(
            app.account.is_some(),
            "FINANCE_ACCOUNT_URL is required for MCP"
        );
        workers.spawn(run_mcp(
            app.clone(),
            address.parse()?,
            std::fs::read(required("FINANCE_WORKLOAD_CA")?)?,
            std::fs::read(required("FINANCE_WORKLOAD_CERT")?)?,
            std::fs::read(required("FINANCE_WORKLOAD_KEY")?)?,
            stopping(stop.subscribe()),
        ));
    }
    if action == "serve" {
        spawn_worker(&mut workers, app.clone(), stop.subscribe());
    }
    let http_stop = stop.subscribe();
    workers.spawn(async move {
        axum::serve(listener, router(app))
            .with_graceful_shutdown(stopping(http_stop))
            .await?;
        Ok(())
    });
    supervise(workers, signal, stop).await
}

async fn stopping(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}

fn spawn_worker(tasks: &mut JoinSet<anyhow::Result<()>>, app: App, stop: watch::Receiver<bool>) {
    tasks.spawn(async move {
        run_worker(app, stopping(stop)).await;
        Ok(())
    });
}

fn termination() -> std::io::Result<impl Future<Output = std::io::Result<()>>> {
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        #[cfg(unix)]
        return tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = term.recv() => Ok(()),
        };
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    })
}

async fn supervise(
    mut tasks: JoinSet<anyhow::Result<()>>,
    signal: impl Future<Output = std::io::Result<()>>,
    stop: watch::Sender<bool>,
) -> anyhow::Result<()> {
    let mut result = tokio::select! {
        biased;
        signal = signal => signal.context("waiting for shutdown signal"),
        task = tasks.join_next() => match task {
            Some(Ok(Ok(()))) | None => Err(anyhow!("finance task exited unexpectedly")),
            Some(Ok(Err(error))) => Err(error),
            Some(Err(error)) => Err(error.into()),
        },
    };
    stop.send_replace(true);
    let drain = async {
        while let Some(task) = tasks.join_next().await {
            let outcome = task
                .context("finance task failed")
                .and_then(|result| result);
            if result.is_ok() {
                result = outcome;
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(25), drain)
        .await
        .is_err()
    {
        tasks.shutdown().await;
        result = result.and(Err(anyhow!("finance shutdown exceeded 25 seconds")));
    }
    result
}

fn is_loopback(address: IpAddr) -> bool {
    address.is_loopback()
}
