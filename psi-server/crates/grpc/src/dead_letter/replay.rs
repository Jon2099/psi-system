use super::{database_error, id, instant, locator};
use crate::ops::{DeadLetterKey, ReplayDeadLetterRequest, ReplayDeadLetterResponse};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use tonic::Status;
use uuid::Uuid;

#[derive(FromRow)]
struct Evidence {
    aggregate_id: Uuid,
    aggregate_version: i64,
    failed_at: Option<DateTime<Utc>>,
    status: String,
    intact: bool,
}

pub(super) async fn apply(
    db: &PgPool,
    actor: &str,
    org: Uuid,
    key: &DeadLetterKey,
    r: &ReplayDeadLetterRequest,
) -> Result<ReplayDeadLetterResponse, Status> {
    locator(&key.direction, &key.peer)?;
    let event = id(&key.event_id)?;
    let expected = instant(&r.expected_failed_at)?;
    let reason = r.reason.trim();
    if !(1..=128).contains(&r.idempotency_key.len())
        || !r.idempotency_key.bytes().all(|b| b.is_ascii_graphic())
        || !(1..=500).contains(&reason.chars().count())
    {
        return Err(Status::invalid_argument("INVALID_REPLAY_REQUEST"));
    }
    let hash = Sha256::digest(
        serde_json::to_vec(&json!([key.direction, key.peer, event, expected, reason]))
            .expect("replay request is serializable"),
    );
    let action = if key.direction == "inbox" {
        "dead_letter.replay_inbox"
    } else {
        "dead_letter.replay_outbox"
    };
    let mut tx = db.begin().await.map_err(database_error)?;
    let claim=sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash)
          VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
        .bind(org).bind(actor).bind(action).bind(&r.idempotency_key).bind(event).bind(hash.as_slice())
        .execute(&mut *tx).await.map_err(database_error)?;
    if claim.rows_affected() == 0 {
        let (stored, receipt): (Vec<u8>, Value) = sqlx::query_as(
            "SELECT request_hash,response_body FROM command_result
            WHERE (org_id,actor_ref,command_type,idem_key)=($1,$2,$3,$4)",
        )
        .bind(org)
        .bind(actor)
        .bind(action)
        .bind(&r.idempotency_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(database_error)?;
        if stored != hash.as_slice() {
            return Err(Status::already_exists("REPLAY_KEY_CONFLICT"));
        }
        if receipt["code"] == "COMMAND_RECEIPT_EXPIRED" {
            return Err(Status::failed_precondition("COMMAND_RECEIPT_EXPIRED"));
        }
        let reply = serde_json::from_value(receipt)
            .map_err(|_| Status::internal("INVALID_STORED_RECEIPT"))?;
        tx.commit().await.map_err(database_error)?;
        return Ok(reply);
    }
    let inbox = key.direction == "inbox";
    let e: Evidence = sqlx::query_as(if inbox {
        include_str!("inbox.sql")
    } else {
        include_str!("outbox.sql")
    })
    .bind(org)
    .bind(event)
    .bind(&key.peer)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?
    .ok_or_else(|| Status::not_found("DEAD_LETTER_NOT_FOUND"))?;
    if e.failed_at != Some(expected) || e.status != if inbox { "dead" } else { "pending" } {
        return Err(Status::failed_precondition("DEAD_LETTER_CHANGED"));
    }
    if !e.intact {
        return Err(Status::failed_precondition("ORIGINAL_ENVELOPE_MISMATCH"));
    }
    if inbox {
        sqlx::query("UPDATE consumer_inbox SET status='pending',attempts=0,next_attempt_at=now(),processed_at=NULL,
            dead_at=NULL,dead_reason=NULL,last_error=NULL
            WHERE (org_id,event_id,producer)=($1,$2,$3)")
            .bind(org).bind(event).bind(&key.peer).execute(&mut *tx).await.map_err(database_error)?;
    } else {
        sqlx::query(
            "UPDATE outbox SET attempts=0,first_failed_at=NULL,dead_at=NULL,next_attempt_at=now()
            WHERE (org_id,event_id,destination)=($1,$2,$3)",
        )
        .bind(org)
        .bind(event)
        .bind(&key.peer)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        sqlx::query(
            "UPDATE outbox_dead_letter SET status='replayed',replayed_at=now(),replayed_by=$4
            WHERE (org_id,event_id,destination)=($1,$2,$3)",
        )
        .bind(org)
        .bind(event)
        .bind(&key.peer)
        .bind(actor)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    }
    let reply = ReplayDeadLetterResponse {
        key: Some(DeadLetterKey {
            org_id: org.to_string(),
            event_id: event.to_string(),
            direction: key.direction.clone(),
            peer: key.peer.clone(),
        }),
        aggregate_id: e.aggregate_id.to_string(),
        aggregate_version: e.aggregate_version,
        failed_at: expected.to_rfc3339(),
        status: "queued".into(),
    };
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,before_summary,
          after_summary,request_id,reason,occurred_at) VALUES($1,$2,$3,$4,'message',$5,$6,$7,$8,$9,now())")
        .bind(org).bind(Uuid::now_v7()).bind(actor).bind(action).bind(event)
        .bind(json!({"status":e.status,"failed_at":expected,"version":e.aggregate_version}))
        .bind(json!({"status":"queued","aggregate_id":e.aggregate_id,"event_id":event,"peer":key.peer}))
        .bind(&r.idempotency_key).bind(reason).execute(&mut *tx).await.map_err(database_error)?;
    sqlx::query(
        "UPDATE command_result SET response_status=200,response_body=$5
        WHERE (org_id,actor_ref,command_type,idem_key)=($1,$2,$3,$4)",
    )
    .bind(org)
    .bind(actor)
    .bind(action)
    .bind(&r.idempotency_key)
    .bind(serde_json::to_value(&reply).expect("replay receipt is serializable"))
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(reply)
}

#[cfg(test)]
mod tests;
