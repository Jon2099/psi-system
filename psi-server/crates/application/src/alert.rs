use crate::command::{Command, Error, Result};
pub use psi_domain::EXPIRY_ALERT_ROLES as ROLES;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum Action {
    Ack,
    Resolve,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub expected_version: i64,
    pub resolution: Option<String>,
}

pub async fn change(
    db: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    action: Action,
    input: Change,
) -> Result<Value> {
    let resolution = input.resolution.as_deref().map(str::trim);
    let (operation, status) = match action {
        Action::Ack if resolution.is_none() => ("alert.ack", "acked"),
        Action::Resolve
            if resolution.is_some_and(|r| !r.is_empty() && r.chars().count() <= 1000) =>
        {
            ("alert.resolve", "resolved")
        }
        _ => return Err(Error::Invalid),
    };
    if input.expected_version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_any_role(&mut tx, ROLES).await?;
    let (warehouse,previous,version):(Uuid,String,i64)=sqlx::query_as("SELECT a.scope_warehouse_id,a.status,a.version FROM alert a
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(a.org_id,a.scope_warehouse_id)
        WHERE a.org_id=$1 AND a.id=$2 AND a.kind='expiry' AND g.member_id=$3 FOR UPDATE OF a FOR SHARE OF g")
        .bind(cmd.org).bind(id).bind(member).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let hash =
        Sha256::digest(serde_json::to_vec(&(id, &input)).expect("alert change serialization"));
    if let Some(reply) = cmd.claim(&mut tx, member, operation, id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    if version != input.expected_version {
        return Err(Error::Version);
    }
    if previous == "resolved" || (status == "acked" && previous != "open") {
        return Err(Error::State);
    }
    sqlx::query(
        "UPDATE alert SET status=$3,version=version+1,
        acked_at=CASE WHEN $3='acked' THEN now() ELSE acked_at END,
        acked_by=CASE WHEN $3='acked' THEN $4 ELSE acked_by END,
        resolved_at=CASE WHEN $3='resolved' THEN now() ELSE resolved_at END,
        resolved_by=CASE WHEN $3='resolved' THEN $4 ELSE resolved_by END,
        resolution=CASE WHEN $3='resolved' THEN $5 ELSE resolution END WHERE org_id=$1 AND id=$2",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(status)
    .bind(member.to_string())
    .bind(resolution)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM alert_delivery WHERE org_id=$1 AND alert_id=$2 AND channel='in_app' AND status='pending'")
        .bind(cmd.org).bind(id).execute(&mut *tx).await?;
    let reply = json!({"id":id,"scope_warehouse_id":warehouse,"previous_status":previous,"status":status,"version":version+1,"resolution":resolution});
    cmd.finish(&mut tx, member, operation, id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
