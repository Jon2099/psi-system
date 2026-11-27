use super::enqueue;
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retry {
    pub expected_version: i64,
    pub rejected_event_id: Uuid,
    pub reason: String,
    pub due_on: Option<NaiveDate>,
}

#[derive(sqlx::FromRow)]
struct Head {
    warehouses: Vec<Uuid>,
    version: i64,
    rejection: Option<Uuid>,
    event: Uuid,
    status: String,
    due_on: NaiveDate,
}

pub async fn retry(pool: &PgPool, cmd: Command<'_>, posting: Uuid, input: Retry) -> Result<Value> {
    if input.expected_version < 1
        || input.rejected_event_id.is_nil()
        || input.reason.trim().is_empty()
        || input.reason.chars().count() > 500
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut h:Head=sqlx::query_as("SELECT t.aggregate_version AS version,t.finance_status AS status,
        t.finance_reply_event_id AS rejection,t.current_event_id AS event,t.due_on,
        ARRAY(SELECT DISTINCT warehouse_id FROM stock_doc_line WHERE org_id=p.org_id AND doc_id=p.doc_id ORDER BY warehouse_id) AS warehouses
        FROM posting p JOIN trade_posting t ON (t.org_id,t.posting_id)=(p.org_id,p.id) WHERE p.org_id=$1 AND p.id=$2 AND p.sealed_at IS NOT NULL
        FOR UPDATE OF p,t").bind(cmd.org).bind(posting).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    if h.warehouses.is_empty() {
        return Err(Error::Hidden);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let hash =
        Sha256::digest(serde_json::to_vec(&(posting, &input)).expect("serializable trade retry"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "trade.retry", posting, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    if h.status != "needs_review" || h.rejection != Some(input.rejected_event_id) {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, true)
        .await?;
    let payload: Value = sqlx::query_scalar(include_str!("retry_payload.sql"))
        .bind(cmd.org)
        .bind(posting)
        .bind(input.rejected_event_id)
        .bind(input.due_on)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::State)?;
    let version = h.version.checked_add(1).ok_or(Error::State)?;
    let event = Uuid::now_v7();
    let time = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    enqueue(&mut tx, &cmd, posting, event, version, time, &payload).await?;
    sqlx::query("UPDATE trade_posting SET finance_status='pending',finance_reply_event_id=NULL,finance_error=NULL,
        current_event_id=$3,aggregate_version=$4,due_on=coalesce($5,due_on) WHERE org_id=$1 AND posting_id=$2")
        .bind(cmd.org).bind(posting).bind(event).bind(version).bind(input.due_on).execute(&mut *tx).await?;
    let reply = json!({"posting_id":posting,"aggregate_version":version,"event_id":event,"finance_status":"pending",
        "rejected_event_id":input.rejected_event_id,"previous_event_id":h.event,"previous_due_on":h.due_on,
        "due_on":payload["due_on"],"reason":input.reason});
    cmd.finish(&mut tx, member, "trade.retry", posting, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
