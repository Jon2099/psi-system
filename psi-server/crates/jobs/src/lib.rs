pub mod archive;
pub mod daily;
pub mod expiry;
pub mod notifications;
pub mod receipt_check;
pub mod replacement;
pub mod replies;
pub mod reversals;
pub mod trace_export;

use chrono::{DateTime, Utc};
use psi_grpc::integration::{EventEnvelope, event_inbox_client::EventInboxClient};
use serde_json::Value;
use sqlx::PgPool;
use std::time::Duration;
use tonic::{Request, transport::Channel};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Pending {
    org_id: Uuid,
    event_id: Uuid,
    event_type: String,
    aggregate_id: Uuid,
    aggregate_version: i64,
    occurred_at: DateTime<Utc>,
    correlation_id: String,
    payload: Value,
    attempts: i32,
    lease_id: Uuid,
}

impl Pending {
    async fn next(db: &PgPool) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(include_str!("claim_outbox.sql"))
            .bind(Uuid::now_v7())
            .fetch_optional(db)
            .await
    }

    async fn deliver(&self, channel: Channel) -> Result<(), &'static str> {
        let envelope = EventEnvelope {
            event_id: self.event_id.to_string(),
            r#type: self.event_type.clone(),
            producer: "psi".into(),
            org_id: self.org_id.to_string(),
            aggregate_id: self.aggregate_id.to_string(),
            aggregate_version: self.aggregate_version,
            occurred_at: self.occurred_at.to_rfc3339(),
            correlation_id: self.correlation_id.clone(),
            payload_json: serde_json::to_vec(&self.payload).expect("stored JSON"),
        };
        let mut request = Request::new(envelope);
        request.set_timeout(Duration::from_secs(3));
        let reply = EventInboxClient::new(channel)
            .deliver(request)
            .await
            .map_err(|e| e.code().description())?
            .into_inner();
        if reply.event_id != self.event_id.to_string() {
            return Err("receipt event ID mismatch");
        }
        Ok(())
    }

    async fn finish(&self, db: &PgPool, ack: Result<(), &str>) -> sqlx::Result<()> {
        let Err(reason) = ack else {
            sqlx::query(
                "UPDATE outbox SET delivered_at=now(),lease_id=NULL,lease_until=NULL
                WHERE org_id=$1 AND event_id=$2 AND lease_id=$3 AND lease_until>now()",
            )
            .bind(self.org_id)
            .bind(self.event_id)
            .bind(self.lease_id)
            .execute(db)
            .await?;
            return Ok(());
        };
        let delay = Duration::from_secs((1_u64 << self.attempts.clamp(0, 14)).min(14400));
        sqlx::query("WITH failed AS (
            UPDATE outbox SET first_failed_at=coalesce(first_failed_at,now()),
                dead_at=CASE WHEN attempts>=20 AND first_failed_at<=now()-interval '24 hours' THEN now() END,
                lease_id=NULL,lease_until=NULL,next_attempt_at=now()+make_interval(secs=>$4)
            WHERE org_id=$1 AND event_id=$2 AND lease_id=$3 AND lease_until>now() RETURNING *
        ) INSERT INTO outbox_dead_letter(org_id,event_id,destination,event_type,payload,error_code,error_detail,attempts,first_failed_at,last_failed_at,status)
            SELECT org_id,event_id,destination,event_type,payload,'DELIVERY_FAILED',$5,attempts,first_failed_at,dead_at,'pending'
            FROM failed WHERE dead_at IS NOT NULL
            ON CONFLICT(org_id,event_id,destination) DO UPDATE SET error_detail=excluded.error_detail,attempts=excluded.attempts,
                first_failed_at=excluded.first_failed_at,last_failed_at=excluded.last_failed_at,status='pending',
                replayed_at=NULL,replayed_by=NULL")
            .bind(self.org_id).bind(self.event_id).bind(self.lease_id).bind(delay.as_secs_f64()).bind(reason).execute(db).await?;
        Ok(())
    }
}

/// The claim and acknowledgement are separate short transactions. Network I/O holds no DB locks.
pub async fn send_next(
    db: &PgPool,
    channel: Channel,
    clock: &psi_clock::Clock,
) -> sqlx::Result<bool> {
    let Some(event) = Pending::next(db).await? else {
        return Ok(false);
    };
    if !clock.healthy() {
        return Ok(false);
    }
    let ack = event.deliver(channel).await;
    if !clock.healthy() {
        return Ok(false);
    }
    event.finish(db, ack).await?;
    tracing::info!(event_id=%event.event_id,posting_id=%event.aggregate_id,aggregate_version=event.aggregate_version,
        correlation_id=%event.correlation_id,attempts=event.attempts,delivery_error=ack.err(),"outbox delivery attempt finished");
    Ok(true)
}

/// Drop expired evidence and its header in one transaction. The command receipt can still explain expiry to its owner.
pub async fn expire_report(db: &PgPool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let key:Option<(Uuid,Uuid)>=sqlx::query_as("SELECT org_id,id FROM report_snapshot WHERE expires_at<=now() ORDER BY expires_at,org_id,id
        LIMIT 1 FOR UPDATE SKIP LOCKED").fetch_optional(&mut *tx).await?;
    if let Some((org, id)) = key {
        sqlx::query("DELETE FROM report_snapshot_row WHERE org_id=$1 AND snapshot_id=$2")
            .bind(org)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM report_snapshot WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(key.is_some())
}

pub async fn prune_command_receipts(db: &PgPool) -> sqlx::Result<bool> {
    let count: i64 = sqlx::query_scalar("SELECT public.prune_command_receipts()")
        .fetch_one(db)
        .await?;
    Ok(count > 0)
}

pub async fn expire_directory_refs(db: &PgPool) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM member_directory_ref WHERE token_hash IN (
        SELECT token_hash FROM member_directory_ref WHERE expires_at<=now() ORDER BY expires_at
        LIMIT 100 FOR UPDATE SKIP LOCKED)",
    )
    .execute(db)
    .await?;
    Ok(deleted.rows_affected() > 0)
}
