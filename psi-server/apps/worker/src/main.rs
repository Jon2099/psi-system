use anyhow::{Context, Result};
use futures_util::FutureExt;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::panic::AssertUnwindSafe;
use std::{env, fs, time::Duration};

fn setting(key: &str) -> Result<String> {
    env::var(key).with_context(|| format!("{key} is required"))
}

async fn run_job<F, Fut>(
    name: &'static str,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    idle: Duration,
    clock: &psi_clock::Clock,
    mut next: F,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = sqlx::Result<bool>>,
{
    while !*shutdown.borrow() {
        if clock.healthy() {
            let task = AssertUnwindSafe(async { next().await }).catch_unwind();
            tokio::pin!(task);
            let result = tokio::select! {
                result = &mut task => result,
                _ = shutdown.changed() => {
                    if tokio::time::timeout(Duration::from_secs(20), &mut task).await.is_err() {
                        tracing::warn!(job=name, "worker job drain deadline reached");
                    }
                    return;
                }
            };
            match result {
                Ok(Ok(true)) => continue,
                Ok(Ok(false)) => {}
                Ok(Err(error)) => tracing::error!(job=name,%error,"worker job failed"),
                Err(_) => tracing::error!(job = name, "worker job panicked"),
            }
        }
        tokio::select! {
            _=shutdown.changed()=>break,
            _=tokio::time::sleep(idle)=>{}
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let db = PgPoolOptions::new()
        .max_connections(6)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(
            setting("DATABASE_URL")?
                .parse::<PgConnectOptions>()?
                .application_name("psi-worker"),
        )
        .await?;
    let channel = psi_grpc::workload_channel(
        setting("FINANCE_GRPC_URL")?,
        fs::read(setting("FINANCE_CA_FILE")?)?,
        fs::read(setting("PSI_CERT_FILE")?)?,
        fs::read(setting("PSI_KEY_FILE")?)?,
    )?;
    use psi_jobs::notifications::{Channel, Dispatcher};
    let alerts = env::var_os("PSI_ALERT_CHANNELS_FILE")
        .map(|path| Dispatcher::load(std::path::Path::new(&path)))
        .transpose()?;
    let trace_storage = psi_application::trace_export::storage::load()?;
    let clock = psi_clock::Clock::load()?;
    let export_next = async || match &trace_storage {
        Some(store) => psi_jobs::trace_export::run_next(&db, store.as_ref(), &clock).await,
        None => Ok(false),
    };
    let expire_export = async || match &trace_storage {
        Some(store) => psi_jobs::trace_export::cleanup_next(&db, store.as_ref()).await,
        None => Ok(false),
    };
    let send_alert = async |channel| match &alerts {
        Some(sender) => sender.deliver_next(&db, channel, &clock).await,
        None => Ok(false),
    };
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let signal_stop = async {
        #[cfg(unix)]
        tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        stop.send_replace(true);
    };
    let scrape_addr = env::var("PSI_METRICS_ADDR")
        .ok()
        .map(|a| a.parse())
        .transpose()?;
    let collector = match (scrape_addr, env::var("PSI_METRICS_DATABASE_URL")) {
        (Some(_), Ok(url)) => Some(
            PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(2))
                .connect_lazy_with(
                    url.parse::<PgConnectOptions>()?
                        .application_name("psi-metrics"),
                ),
        ),
        _ => None,
    };
    let mut sampling_shutdown = shutdown.clone();
    let sample = clock.run(&db, async move {
        let _ = sampling_shutdown.wait_for(|done| *done).await;
    });
    let mut scrape_shutdown = shutdown.clone();
    let metrics_clock = clock.clone();
    let scrape = async {
        let Some(address) = scrape_addr else { return };
        let result = psi_observability::serve(
            address,
            db.clone(),
            None,
            collector,
            metrics_clock,
            async move {
                let _ = scrape_shutdown.wait_for(|done| *done).await;
            },
        )
        .await;
        if let Err(error) = result {
            tracing::error!(%error,"worker metrics listener failed");
        }
    };
    let poll = Duration::from_millis(250);
    let maintenance = Duration::from_secs(2);
    tokio::join!(
        signal_stop,
        scrape,
        sample,
        run_job("finance_delivery", shutdown.clone(), poll, &clock, || {
            psi_jobs::send_next(&db, channel.clone(), &clock)
        }),
        run_job(
            "overdue_trade_receipts",
            shutdown.clone(),
            maintenance,
            &clock,
            || { psi_jobs::receipt_check::recover_next(&db, channel.clone(), &clock) }
        ),
        run_job(
            "event_archives",
            shutdown.clone(),
            Duration::from_secs(60),
            &clock,
            || psi_jobs::archive::archive_next(&db)
        ),
        run_job(
            "alert_archives",
            shutdown.clone(),
            Duration::from_secs(60),
            &clock,
            || { psi_jobs::archive::archive_alert_next(&db) }
        ),
        run_job(
            "rejected_trade_proofs",
            shutdown.clone(),
            maintenance,
            &clock,
            || { psi_jobs::replacement::verify_next(&db, channel.clone(), &clock) }
        ),
        run_job("reversal_holds", shutdown.clone(), poll, &clock, || {
            psi_jobs::reversals::recover_next(&db, channel.clone(), &clock)
        }),
        run_job("finance_replies", shutdown.clone(), poll, &clock, || {
            psi_jobs::replies::apply_next(&db)
        }),
        run_job("expiry_scan", shutdown.clone(), maintenance, &clock, || {
            psi_jobs::expiry::scan_next(&db, alerts.as_ref())
        }),
        run_job(
            "webhook_alerts",
            shutdown.clone(),
            maintenance,
            &clock,
            || { send_alert(Channel::Webhook) }
        ),
        run_job(
            "email_alerts",
            shutdown.clone(),
            maintenance,
            &clock,
            || send_alert(Channel::Email)
        ),
        run_job("in_app_alerts", shutdown.clone(), poll, &clock, || {
            psi_jobs::expiry::deliver_next(&db)
        }),
        run_job("reservation_expiry", shutdown.clone(), poll, &clock, || {
            psi_application::sales::expire_next(&db)
        }),
        run_job(
            "transit_archive",
            shutdown.clone(),
            maintenance,
            &clock,
            || { psi_application::transfer::archive_next(&db) }
        ),
        run_job(
            "inventory_daily_balance",
            shutdown.clone(),
            maintenance,
            &clock,
            || psi_jobs::daily::project_next(&db)
        ),
        run_job(
            "directory_ref_expiry",
            shutdown.clone(),
            maintenance,
            &clock,
            || psi_jobs::expire_directory_refs(&db)
        ),
        run_job(
            "trade_scan_expiry",
            shutdown.clone(),
            Duration::from_secs(60),
            &clock,
            || { psi_grpc::trade_scan::expire(&db) }
        ),
        run_job(
            "trace_export",
            shutdown.clone(),
            maintenance,
            &clock,
            export_next
        ),
        run_job(
            "trace_export_cleanup",
            shutdown.clone(),
            maintenance,
            &clock,
            expire_export
        ),
        run_job(
            "command_receipt_retention",
            shutdown.clone(),
            Duration::from_secs(60),
            &clock,
            || psi_jobs::prune_command_receipts(&db)
        ),
        run_job("report_expiry", shutdown, maintenance, &clock, || {
            psi_jobs::expire_report(&db)
        })
    );
    Ok(())
}
