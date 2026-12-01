use axum::{
    Router,
    extract::State,
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::get,
};
use sqlx::PgPool;
use std::{
    fmt::Write,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;

const BUCKETS: [u64; 14] = [
    5, 10, 25, 50, 100, 200, 300, 500, 750, 1000, 2000, 5000, 10000, 30000,
];
const BUCKET_LABELS: [&str; 14] = [
    "0.005", "0.01", "0.025", "0.05", "0.1", "0.2", "0.3", "0.5", "0.75", "1", "2", "5", "10", "30",
];
const OUTCOMES: [&str; 4] = ["2xx", "4xx", "5xx", "other"];
const OPERATIONS: [&str; 3] = ["posting", "report", "other"];
type Samples = [[Histogram; OUTCOMES.len()]; OPERATIONS.len()];

#[derive(Clone, Default)]
pub struct HttpMetrics(Arc<Mutex<Samples>>);

#[derive(Clone, Copy, Default)]
struct Histogram {
    buckets: [u64; BUCKETS.len()],
    count: u64,
    micros: u128,
}

impl HttpMetrics {
    pub fn record(&self, route: &str, method: &str, status: u16, elapsed: Duration) {
        if !route.starts_with("/api/v1/") {
            return;
        }
        let operation = if route.starts_with("/api/v1/reports/") {
            1
        } else if method == "POST"
            && (route.ends_with("/post")
                || (route.starts_with("/api/v1/transfers/")
                    && ["/dispatch", "/receive", "/send-back", "/losses"]
                        .iter()
                        .any(|suffix| route.ends_with(suffix)))
                || route == "/api/v1/unidentified-returns/{id}/claim")
        {
            0
        } else {
            2
        };
        let outcome = match status / 100 {
            2 => 0,
            4 => 1,
            5 => 2,
            _ => 3,
        };
        let mut samples = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let histogram = &mut samples[operation][outcome];
        let micros = elapsed.as_micros();
        let index = BUCKETS.partition_point(|ms| u128::from(*ms) * 1000 < micros);
        if let Some(bucket) = histogram.buckets.get_mut(index) {
            *bucket += 1;
        }
        histogram.count += 1;
        histogram.micros += micros;
    }

    fn write(&self, body: &mut String) {
        let samples = *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let name = "psi_http_request_duration_seconds";
        describe(
            body,
            name,
            "histogram",
            "Duration of a matched PSI HTTP request by operation and outcome.",
        );

        for (operation, row) in OPERATIONS.into_iter().zip(samples) {
            for (outcome, h) in OUTCOMES.into_iter().zip(row) {
                let labels = format!("operation=\"{operation}\",outcome=\"{outcome}\"");
                let mut cumulative = 0;
                for (label, n) in BUCKET_LABELS.into_iter().zip(h.buckets) {
                    cumulative += n;
                    writeln!(
                        body,
                        "{name}_bucket{{{labels},le=\"{label}\"}} {cumulative}"
                    )
                    .unwrap();
                }
                writeln!(body, "{name}_bucket{{{labels},le=\"+Inf\"}} {}", h.count).unwrap();
                writeln!(
                    body,
                    "{name}_sum{{{labels}}} {}.{:06}",
                    h.micros / 1_000_000,
                    h.micros % 1_000_000
                )
                .unwrap();
                writeln!(body, "{name}_count{{{labels}}} {}", h.count).unwrap();
            }
        }
    }
}

fn describe(body: &mut String, name: &str, kind: &str, help: &str) {
    writeln!(body, "# HELP {name} {help}\n# TYPE {name} {kind}").unwrap();
}

fn write_clock(body: &mut String, clock: &psi_clock::Clock) {
    let state = clock.health();
    for (name, value, help) in [
        (
            "psi_clock_guard_enabled",
            state.enabled,
            "Whether the clock guard is configured for this process.",
        ),
        (
            "psi_clock_healthy",
            state.healthy,
            "Whether clock checks permit new requests and jobs.",
        ),
        (
            "psi_clock_warning",
            state.warning,
            "Whether a sampled clock error bound meets the warning threshold.",
        ),
    ] {
        describe(body, name, "gauge", help);
        writeln!(body, "{name} {}", u8::from(value)).unwrap();
    }
    let name = "psi_clock_bound_seconds";
    describe(
        body,
        name,
        "gauge",
        "Estimated maximum clock error for the sampled source.",
    );
    for (source, value) in [
        ("node", state.node_bound_seconds),
        ("database", state.database_bound_seconds),
    ] {
        if let Some(value) = value {
            writeln!(body, "{name}{{source=\"{source}\"}} {value:.6}").unwrap();
        }
    }
    for (name, value, help) in [
        (
            "psi_clock_sample_age_seconds",
            state.sample_age_seconds,
            "Monotonic age of the last clock probe.",
        ),
        (
            "psi_clock_reference_age_seconds",
            state.reference_age_seconds,
            "Chrony reference measurement age when probed.",
        ),
    ] {
        if let Some(value) = value {
            describe(body, name, "gauge", help);
            writeln!(body, "{name} {value:.6}").unwrap();
        }
    }
}

#[derive(Clone)]
struct Endpoint {
    db: PgPool,
    http: Option<HttpMetrics>,
    collector: PgPool,
    clock: psi_clock::Clock,
}

async fn scrape(State(app): State<Endpoint>) -> Response {
    let mut body = String::new();
    write_clock(&mut body, &app.clock);
    let open = app.db.size();
    let idle = app.db.num_idle().min(open as usize);
    for (name, value, help) in [
        (
            "psi_db_pool_open_connections",
            open,
            "Open connections in this process pool.",
        ),
        (
            "psi_db_pool_idle_connections",
            idle as u32,
            "Open connections available for work in this process pool.",
        ),
        (
            "psi_db_pool_max_connections",
            app.db.options().get_max_connections(),
            "Configured connection limit for this process pool.",
        ),
    ] {
        describe(&mut body, name, "gauge", help);
        writeln!(body, "{name} {value}").unwrap();
    }
    if let Some(http) = app.http {
        http.write(&mut body);
    } else {
        let query =
            sqlx::query_as::<_, (String, Option<String>, String)>(include_str!("health.sql"))
                .fetch_all(&app.collector);
        let Ok(Ok(rows)) = tokio::time::timeout(Duration::from_secs(3), query).await else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "metrics database unavailable\n",
            )
                .into_response();
        };
        let mut last = String::new();
        // Sort metric families before emission so their TYPE and samples stay together.
        let mut rows = rows;
        rows.sort();
        for (family, label, value) in rows {
            if family != last {
                let kind = if family.ends_with("_total") {
                    "counter"
                } else {
                    "gauge"
                };
                let help = match family.as_str() {
                    "psi_db_audit_months_missing" => {
                        "Missing monthly audit partitions for the current and next three UTC months."
                    }
                    "psi_db_queue_items" => "Current records or jobs in the database queue.",
                    "psi_db_queue_oldest_age_seconds" => {
                        "Age of the oldest record or overdue job in the database queue."
                    }
                    "psi_db_transaction_commits_total" => {
                        "Committed PostgreSQL transactions in this database."
                    }
                    "psi_db_transaction_rollbacks_total" => {
                        "Rolled back PostgreSQL transactions in this database."
                    }
                    "psi_db_deadlocks_total" => {
                        "Deadlocks detected by PostgreSQL in this database."
                    }
                    "psi_db_psi_sessions" => "Connections named as PSI API or Worker sessions.",
                    "psi_db_visible_psi_sessions" => {
                        "PSI API or Worker sessions visible to the processor scraping metrics."
                    }
                    "psi_db_psi_lock_waiters" => {
                        "Visible PSI API or Worker sessions currently waiting for a PostgreSQL lock."
                    }
                    "psi_db_receipt_discrepancies_total" => {
                        "Historical PSI trade receipt discrepancies registered in the database."
                    }
                    _ => "Current database measurement.",
                };
                describe(&mut body, &family, kind, help);
                last = family.clone();
            }
            if let Some(label) = label {
                writeln!(body, "{family}{{queue=\"{label}\"}} {value}").unwrap();
            } else {
                writeln!(body, "{family} {value}").unwrap();
            }
        }
    }
    (
        [(CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

/// The scraper listens separately from the application router.
pub async fn serve(
    address: SocketAddr,
    db: PgPool,
    http: Option<HttpMetrics>,
    collector: Option<PgPool>,
    clock: psi_clock::Clock,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    if !address.ip().is_loopback()
        && std::env::var("PSI_METRICS_PRIVATE_NETWORK").as_deref() != Ok("true")
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "non-loopback metrics requires PSI_METRICS_PRIVATE_NETWORK=true on an isolated monitoring network",
        ));
    }
    let listener = TcpListener::bind(address).await?;
    let collector = collector.unwrap_or_else(|| db.clone());
    let app = Router::new()
        .route("/metrics", get(scrape))
        .with_state(Endpoint {
            db,
            http,
            collector,
            clock,
        });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_preserves_bucket_boundaries_and_separates_posting_outcomes() {
        let metric = HttpMetrics::default();
        metric.record(
            "/api/v1/receipts/{id}/post",
            "POST",
            200,
            Duration::from_millis(500),
        );
        metric.record(
            "/api/v1/transfers/{id}/dispatch",
            "POST",
            200,
            Duration::from_micros(500_001),
        );
        metric.record(
            "/api/v1/receipts/{id}/post",
            "POST",
            409,
            Duration::from_millis(50),
        );
        metric.record(
            "/api/v1/reports/inventory-period",
            "POST",
            201,
            Duration::from_millis(80),
        );
        metric.record("/health/live", "GET", 204, Duration::from_millis(1));
        let mut body = String::new();
        metric.write(&mut body);
        let prefix = "psi_http_request_duration_seconds";
        assert!(body.contains(&format!(
            "{prefix}_bucket{{operation=\"posting\",outcome=\"2xx\",le=\"0.5\"}} 1"
        )));
        assert!(body.contains(&format!(
            "{prefix}_bucket{{operation=\"posting\",outcome=\"2xx\",le=\"0.75\"}} 2"
        )));
        assert!(body.contains(&format!(
            "{prefix}_sum{{operation=\"posting\",outcome=\"2xx\"}} 1.000001"
        )));
        assert!(body.contains(&format!(
            "{prefix}_count{{operation=\"posting\",outcome=\"4xx\"}} 1"
        )));
        assert!(body.contains(&format!(
            "{prefix}_count{{operation=\"report\",outcome=\"2xx\"}} 1"
        )));
        assert!(body.contains(&format!(
            "{prefix}_count{{operation=\"other\",outcome=\"2xx\"}} 0"
        )));
    }
}
