use sqlx::PgPool;
use std::time::Duration;
use tokio::sync::Semaphore;

pub async fn observe(pools: &[(&str, &PgPool)], streams: Option<(&Semaphore, usize)>) {
    let debug = tracing::enabled!(target: "psi_agent_service::capacity", tracing::Level::DEBUG);
    let mut tick = tokio::time::interval(Duration::from_secs(if debug { 1 } else { 60 }));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        for &(role, pool) in pools {
            let connections = pool.size();
            let idle = pool.num_idle().min(connections as usize);
            tracing::info!(target: "psi_agent_service::capacity", role, connections, idle,
                busy = connections as usize - idle, limit = pool.options().get_max_connections(), "agent database pool sample");
        }
        if let Some((permits, limit)) = streams {
            tracing::info!(target: "psi_agent_service::capacity", active = limit - permits.available_permits(), limit,
                "agent event streams sample");
        }
    }
}
