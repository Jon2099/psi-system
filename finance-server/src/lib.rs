mod accounts;
mod api;
mod auth;
mod clearing;
mod error;
mod events;
mod funds;
mod history;
mod maintenance;
mod mcp;
mod membership;
mod read;
mod reconciliation;
mod settlement;
mod trade_scan_run;
pub use trade_scan_run::run as reconcile_trades;

pub mod account {
    tonic::include_proto!("account.v1");
}
pub mod integration {
    tonic::include_proto!("integration.v1");
}
pub mod reversal {
    tonic::include_proto!("finance.v1");
}
pub mod psi {
    tonic::include_proto!("psi.v1");
}
pub mod directory {
    tonic::include_proto!("directory.v1");
}

use axum::Router;
use error::{Error, Result};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use tonic::transport::Channel;
use uuid::Uuid;

#[derive(Clone)]
pub struct App {
    pub db: PgPool,
    pub simulation: bool,
    pub account: Option<Channel>,
    pub psi: Option<Channel>,
    pub cursor_key: [u8; 32],
    pub organization_names: std::sync::Arc<std::collections::BTreeMap<uuid::Uuid, String>>,
}

pub async fn migrate(db: &PgPool, simulation: bool) -> anyhow::Result<()> {
    sqlx::migrate!().run(db).await?;
    let mode = if simulation { "simulation" } else { "standard" };
    sqlx::query("INSERT INTO finance_installation (mode) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(mode)
        .execute(db)
        .await?;
    verify_mode(db, simulation).await
}

pub async fn verify_mode(db: &PgPool, simulation: bool) -> anyhow::Result<()> {
    let current: Option<String> =
        sqlx::query_scalar("SELECT mode FROM finance_installation WHERE singleton")
            .fetch_optional(db)
            .await?;
    let expected = if simulation { "simulation" } else { "standard" };
    anyhow::ensure!(
        current.as_deref() == Some(expected),
        "database installation mode does not match process mode"
    );
    Ok(())
}

pub fn router(app: App) -> Router {
    api::router(app)
}

pub use events::{run_grpc, run_worker};
pub use history::{bootstrap as bootstrap_history, consume as consume_history};
pub use maintenance::{
    archive_events, check_balances, prepare_audit_partitions, prune_command_receipts, replay_inbox,
    replay_outbox,
};
pub use mcp::run_mcp;
pub use read::{issue_snapshot, issue_snapshot_at};

pub async fn bootstrap_admin(
    db: &PgPool,
    org: Uuid,
    issuer: &str,
    subject: Uuid,
) -> anyhow::Result<Uuid> {
    auth::bootstrap(db, org, issuer, &subject.to_string(), &["admin"])
        .await
        .map_err(|e| anyhow::anyhow!(e.code))
}

pub async fn seed_simulation(db: &PgPool) -> anyhow::Result<Value> {
    verify_mode(db, true).await?;
    let org = Uuid::now_v7();
    let mut actors = serde_json::Map::new();
    for (name, roles) in [
        ("operator", ["admin", "cashier", "allocator"].as_slice()),
        ("reviewer", ["approver", "reconciler", "viewer"].as_slice()),
        ("viewer", ["viewer"].as_slice()),
    ] {
        let subject = Uuid::now_v7().to_string();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let member_id = auth::bootstrap(db, org, "urn:psi:finance-demo", &subject, roles)
            .await
            .map_err(|e| anyhow::anyhow!(e.code))?;
        sqlx::query("INSERT INTO finance_demo_credential VALUES ($1,$2,$3)")
            .bind(auth::digest(token.as_bytes()))
            .bind(org)
            .bind(subject)
            .execute(db)
            .await?;
        actors.insert(
            name.into(),
            serde_json::json!({"member_id":member_id,"token":token}),
        );
    }
    // A verified account subject that is not yet a finance member. Tests for
    // POST /members use it as the target of the first binding.
    let candidate_subject = Uuid::now_v7().to_string();
    let candidate_token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    sqlx::query("INSERT INTO finance_demo_credential VALUES ($1,$2,$3)")
        .bind(auth::digest(candidate_token.as_bytes()))
        .bind(org)
        .bind(&candidate_subject)
        .execute(db)
        .await?;
    actors.insert(
        "candidate".into(),
        serde_json::json!({"subject":candidate_subject,"token":candidate_token}),
    );
    Ok(serde_json::json!({"org_id":org,"actors":actors}))
}

pub(crate) async fn audit(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Option<Uuid>,
    action: &str,
    subject: Option<Uuid>,
    details: Value,
) -> Result<()> {
    audit_with_id(conn, org, Uuid::now_v7(), actor, action, subject, details).await
}

pub(crate) async fn audit_with_id(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    actor: Option<Uuid>,
    action: &str,
    subject: Option<Uuid>,
    details: Value,
) -> Result<()> {
    sqlx::query("INSERT INTO finance_audit (org_id,id,actor_member_id,action,subject_id,details) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(org).bind(id).bind(actor).bind(action).bind(subject).bind(details)
        .execute(conn).await?;
    Ok(())
}

pub(crate) fn missing<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(Error::missing)
}
