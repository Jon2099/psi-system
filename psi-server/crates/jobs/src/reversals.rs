use psi_grpc::finance::{
    AcquireRequest, ReleaseRequest, reversal_hold_service_client::ReversalHoldServiceClient,
};
use sqlx::PgPool;
use tonic::{Code, Status, transport::Channel};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Work {
    org_id: Uuid,
    doc_id: Uuid,
    request_id: Uuid,
    hold_id: Option<Uuid>,
    acquire_unresolved: bool,
    originals: Vec<Uuid>,
    requested: Vec<Uuid>,
}
enum Outcome {
    Held(Uuid),
    Released(Uuid),
    Refused(&'static str),
    Retry(&'static str),
}

impl Work {
    async fn dispatch(&self, channel: Channel) -> Outcome {
        if self.originals.is_empty() || self.originals != self.requested {
            return Outcome::Retry("REVERSAL_SOURCE_MISMATCH");
        }
        let mut client = ReversalHoldServiceClient::new(channel);
        let result = match self.hold_id {
            Some(hold) => {
                client
                    .release(ReleaseRequest {
                        org_id: self.org_id.to_string(),
                        request_id: self.request_id.to_string(),
                        hold_id: hold.to_string(),
                        reason: "进销存已登记取消冲销".into(),
                    })
                    .await
            }
            None => {
                client
                    .acquire(AcquireRequest {
                        org_id: self.org_id.to_string(),
                        request_id: self.request_id.to_string(),
                        original_line_ids: self.requested.iter().map(Uuid::to_string).collect(),
                    })
                    .await
            }
        };
        match result {
            Ok(reply) => {
                let reply = reply.into_inner();
                let Ok(id) = Uuid::parse_str(&reply.hold_id) else {
                    return Outcome::Retry("HOLD_RESPONSE_MISMATCH");
                };
                if id.is_nil() || self.hold_id.is_some_and(|saved| saved != id) {
                    return Outcome::Retry("HOLD_RESPONSE_MISMATCH");
                }
                match reply.status.as_str() {
                    "held" if self.hold_id.is_none() => Outcome::Held(id),
                    "released" | "expired" => Outcome::Released(id),
                    _ => Outcome::Retry("HOLD_RESPONSE_MISMATCH"),
                }
            }
            Err(status) => self.failure(status),
        }
    }
    fn failure(&self, status: Status) -> Outcome {
        let code = match (status.code(), status.message()) {
            (Code::FailedPrecondition, "REVERSAL_ITEM_IN_USE") => "REVERSAL_ITEM_IN_USE",
            (Code::FailedPrecondition, "ITEM_FROZEN") => "ITEM_FROZEN",
            (Code::FailedPrecondition, "TRADE_ALREADY_REVERSED") => "TRADE_ALREADY_REVERSED",
            (Code::AlreadyExists, _) => return Outcome::Retry("HOLD_REQUEST_CONFLICT"),
            _ => return Outcome::Retry("FINANCE_HOLD_UNCONFIRMED"),
        };
        if self.hold_id.is_none() && !self.acquire_unresolved {
            Outcome::Refused(code)
        } else {
            Outcome::Retry(code)
        }
    }
}

pub async fn recover_next(
    db: &PgPool,
    channel: Channel,
    clock: &psi_clock::Clock,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let next:Option<Work>=sqlx::query_as("SELECT r.org_id,r.doc_id,r.request_id,r.hold_id,r.acquire_unresolved,
        ARRAY(SELECT t.doc_line_id FROM trade_line t WHERE (t.org_id,t.posting_id)=(r.org_id,r.original_posting_id) ORDER BY t.doc_line_id) originals,
        ARRAY(SELECT s.original_line_id FROM reversal_source s WHERE (s.org_id,s.doc_id)=(r.org_id,r.doc_id) ORDER BY s.original_line_id) requested
        FROM reversal_request r JOIN stock_doc d ON (d.org_id,d.id)=(r.org_id,r.doc_id)
        WHERE ((r.state='acquiring' AND d.status='approved') OR r.state='cancelling')
          AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<=now())
        ORDER BY next_attempt_at,r.org_id,r.doc_id LIMIT 1 FOR UPDATE OF r SKIP LOCKED")
        .fetch_optional(&mut *tx).await?;
    let Some(work) = next else { return Ok(false) };
    let lease = Uuid::now_v7();
    sqlx::query("UPDATE reversal_request SET lease_id=$3,lease_until=clock_timestamp()+interval '15 seconds',
        acquire_unresolved=acquire_unresolved OR hold_id IS NULL WHERE org_id=$1 AND doc_id=$2")
        .bind(work.org_id).bind(work.doc_id).bind(lease).execute(&mut *tx).await?;
    tx.commit().await?;
    if !clock.healthy() {
        return Ok(false);
    }
    let outcome = work.dispatch(channel).await;
    if !clock.healthy() {
        return Ok(false);
    }
    let (state, hold, error, unresolved) = match outcome {
        Outcome::Held(id) => ("held", Some(id), None, false),
        Outcome::Released(id) => ("released", Some(id), None, false),
        Outcome::Refused(code) => ("denied", None, Some(code), false),
        Outcome::Retry(code) => ("retry", None, Some(code), true),
    };
    // The cancellation decision may already be committed when an Acquire reply arrives.
    sqlx::query("UPDATE reversal_request SET
        state=CASE WHEN $4='held' AND state='acquiring' THEN 'held'
                   WHEN $4 IN ('denied','released') AND state='cancelling' THEN 'cancelled'
                   WHEN $4 IN ('denied','released') AND state='acquiring' THEN 'denied' ELSE state END,
        hold_id=coalesce(hold_id,$5),
        last_error=CASE WHEN $4='released' AND state='acquiring' THEN 'HOLD_ALREADY_RELEASED' ELSE $6 END,
        acquire_unresolved=$7,lease_id=NULL,lease_until=NULL,
        next_attempt_at=clock_timestamp()+CASE WHEN $4='retry'
            THEN interval '5 seconds' ELSE interval '0 seconds' END
        WHERE org_id=$1 AND doc_id=$2 AND lease_id=$3 AND state IN ('acquiring','cancelling')")
        .bind(work.org_id).bind(work.doc_id).bind(lease).bind(state).bind(hold).bind(error).bind(unresolved).execute(db).await?;
    Ok(true)
}
