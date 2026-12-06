use super::grpc::{Rpc, require_peer, rpc_id};
use crate::reversal::{
    TradeReceiptEnvelope, TradeReceiptEvidence, TradeReceiptLine, TradeReceiptRequest,
    trade_reconciliation_service_server::TradeReconciliationService,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgConnection;
use tonic::{Request, Response, Status};
use uuid::Uuid;

fn unavailable(_: sqlx::Error) -> Status {
    Status::unavailable("TRADE_RECEIPT_UNAVAILABLE")
}
fn inconsistent() -> Status {
    Status::failed_precondition("TRADE_RECEIPT_EVIDENCE_MISMATCH")
}

#[derive(sqlx::FromRow)]
struct Receipt {
    event_id: Uuid,
    kind: String,
    occurred_at: DateTime<Utc>,
    payload: Option<Value>,
}

#[tonic::async_trait]
impl TradeReconciliationService for Rpc {
    async fn list_postings(
        &self,
        request: Request<trade_scan::ListPostingsRequest>,
    ) -> Result<Response<trade_scan::PostingPage>, Status> {
        require_peer(&request, &["psi-server"])?;
        let q = request.into_inner();
        let org = rpc_id(&q.org_id)?;
        self.check_scope(org)?;
        let page = trade_scan::list(
            &self.app.db,
            org,
            q,
            trade_scan::Window::ReceiptTime,
            include_str!("postings.sql"),
        )
        .await?;
        Ok(Response::new(page))
    }

    async fn get_receipt(
        &self,
        request: Request<TradeReceiptRequest>,
    ) -> Result<Response<TradeReceiptEvidence>, Status> {
        require_peer(&request, &["psi-server"])?;
        let q = request.into_inner();
        let org = rpc_id(&q.org_id)?;
        self.check_scope(org)?;
        let posting = rpc_id(&q.posting_id)?;
        if q.aggregate_version < 1 {
            return Err(Status::invalid_argument("INVALID_EVENT_VERSION"));
        }
        let mut tx = self.app.db.begin().await.map_err(unavailable)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let evidence = read(&mut tx, org, posting, q.aggregate_version).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(Response::new(evidence))
    }
}

async fn read(
    db: &mut PgConnection,
    org: Uuid,
    posting: Uuid,
    version: i64,
) -> Result<TradeReceiptEvidence, Status> {
    let (time, watermark): (DateTime<Utc>, String) =
        sqlx::query_as("SELECT transaction_timestamp(),pg_current_snapshot()::text")
            .fetch_one(&mut *db)
            .await
            .map_err(unavailable)?;
    let inbox: Option<(Uuid, String, DateTime<Utc>, Option<String>)> = sqlx::query_as(
        "SELECT event_id,status,received_at,dead_reason FROM finance_inbox
        WHERE producer='psi' AND org_id=$1 AND aggregate_id=$2 AND aggregate_version=$3",
    )
    .bind(org)
    .bind(posting)
    .bind(version)
    .fetch_optional(&mut *db)
    .await
    .map_err(unavailable)?;
    let output:Option<Receipt>=sqlx::query_as("SELECT o.event_id,o.kind,o.occurred_at,coalesce(o.payload,a.payload) AS payload FROM finance_outbox o
        LEFT JOIN finance_archive.outbox a USING (org_id,event_id)
        WHERE o.org_id=$1 AND o.destination='psi' AND o.aggregate_id=$2 AND o.aggregate_version=$3")
        .bind(org).bind(posting).bind(version).fetch_optional(&mut *db).await.map_err(unavailable)?;
    let mut data = TradeReceiptEvidence {
        org_id: org.to_string(),
        posting_id: posting.to_string(),
        aggregate_version: version,
        read_at: time.to_rfc3339(),
        source_watermark: watermark,
        ..Default::default()
    };
    let Some((event, state, received, reason)) = inbox else {
        if output.is_some() {
            return Err(inconsistent());
        }
        let orphan:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM open_item WHERE org_id=$1 AND posting_id=$2 AND source_system='psi')
            AND NOT EXISTS (SELECT FROM finance_inbox WHERE producer='psi' AND org_id=$1 AND aggregate_id=$2)")
            .bind(org).bind(posting).fetch_one(db).await.map_err(unavailable)?;
        if orphan {
            return Err(inconsistent());
        }
        data.status = "missing".into();
        return Ok(data);
    };
    data.received_event_id = event.to_string();
    data.received_at = received.to_rfc3339();
    if state != "applied" {
        if output.is_some() || !matches!(state.as_str(), "pending" | "dead") {
            return Err(inconsistent());
        }
        data.status = state;
        data.dead_reason = reason.unwrap_or_default();
        return Ok(data);
    }
    let output = output.ok_or_else(inconsistent)?;
    let payload = output.payload.ok_or_else(inconsistent)?;
    let correlation = payload["correlation_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(inconsistent)?;
    if payload["posting_id"] != data.posting_id || payload["aggregate_version"] != version {
        return Err(inconsistent());
    }
    match output.kind.as_str() {
        "FinanceEntryPosted.v1" => {
            data.status = "booked".into();
            data.lines=sqlx::query_as::<_,TradeReceiptLine>(
                "SELECT o.id::text AS entry_id,o.line_id::text,coalesce(o.order_line_id::text,'') AS order_line_id,
                         coalesce(orig.line_id::text,'') AS original_line_id,c.currency,o.entry_type,c.amount_minor,o.cost_minor
                 FROM open_item o JOIN clearing_item c USING(org_id,id)
                 LEFT JOIN open_item orig ON (orig.org_id,orig.id)=(o.org_id,o.original_item_id)
                 WHERE o.org_id=$1 AND o.posting_id=$2 AND o.source_system='psi' ORDER BY o.line_id")
                .bind(org).bind(posting).fetch_all(db).await.map_err(unavailable)?;
        }
        "FinanceEntryRejected.v1" => {
            data.status = "rejected".into();
            data.current_rejection_without_entries = sqlx::query_scalar("SELECT EXISTS (
                SELECT FROM finance_current_rejection($1,$2) WHERE (version,rejection)=($3,$4))
                AND NOT EXISTS(SELECT FROM finance_trade_replacement WHERE org_id=$1 AND original_posting_id=$2)")
                .bind(org).bind(posting).bind(version).bind(output.event_id).fetch_one(db).await.map_err(unavailable)?;
        }
        _ => return Err(inconsistent()),
    }
    data.receipt = Some(TradeReceiptEnvelope {
        event_id: output.event_id.to_string(),
        event_type: output.kind,
        occurred_at: output.occurred_at.to_rfc3339(),
        correlation_id: correlation.to_owned(),
        payload_json: serde_json::to_vec(&payload).expect("stored JSON"),
    });
    Ok(data)
}
