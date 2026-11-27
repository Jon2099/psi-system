use chrono::{DateTime, Utc};
use psi_grpc::finance::{
    TradeReceiptRequest, trade_reconciliation_service_client::TradeReconciliationServiceClient,
};
use serde_json::Value;
use sqlx::PgPool;
use tonic::{Request, transport::Channel};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Check {
    org_id: Uuid,
    doc_id: Uuid,
    original_posting_id: Uuid,
    original_version: i64,
    current_event_id: Uuid,
    rejected_event_id: Uuid,
    receipt: Option<Value>,
}
impl Check {
    async fn confirm(&self, channel: Channel) -> Option<(DateTime<Utc>, String)> {
        let mut req = Request::new(TradeReceiptRequest {
            org_id: self.org_id.to_string(),
            posting_id: self.original_posting_id.to_string(),
            aggregate_version: self.original_version,
        });
        req.set_timeout(std::time::Duration::from_secs(5));
        let reply = TradeReconciliationServiceClient::new(channel)
            .get_receipt(req)
            .await
            .ok()?
            .into_inner();
        if !reply.current_rejection_without_entries
            || reply.status != "rejected"
            || reply.org_id != self.org_id.to_string()
            || reply.posting_id != self.original_posting_id.to_string()
            || reply.aggregate_version != self.original_version
            || reply.received_event_id != self.current_event_id.to_string()
            || !reply.lines.is_empty()
            || reply.source_watermark.is_empty()
        {
            return None;
        }
        let receipt = reply.receipt?;
        let body: Value = serde_json::from_slice(&receipt.payload_json).ok()?;
        if receipt.event_type != "FinanceEntryRejected.v1"
            || receipt.event_id != self.rejected_event_id.to_string()
            || Some(&body) != self.receipt.as_ref()
            || body["posting_id"] != reply.posting_id
            || body["aggregate_version"] != self.original_version
        {
            return None;
        }
        Some((reply.read_at.parse().ok()?, reply.source_watermark))
    }
}
pub async fn verify_next(
    db: &PgPool,
    channel: Channel,
    clock: &psi_clock::Clock,
) -> sqlx::Result<bool> {
    let attempt = Uuid::now_v7();
    let work:Option<Check>=sqlx::query_as("WITH due AS (
        SELECT c.org_id,c.doc_id,r.current_event_id,coalesce(i.payload,a.payload) AS receipt
        FROM rejected_trade_correction c JOIN stock_doc d ON (d.org_id,d.id)=(c.org_id,c.doc_id)
        JOIN current_psi_rejection r ON (r.org_id,r.posting_id,r.aggregate_version,r.rejection)=(c.org_id,c.original_posting_id,c.original_version,c.rejected_event_id)
        JOIN consumer_inbox i ON i.org_id=c.org_id AND i.producer='finance' AND i.event_id=r.rejection
        LEFT JOIN psi_archive.consumer_inbox a USING(producer,event_id)
        WHERE d.status='approved' AND c.proof_status<>'verified' AND c.next_check_at<=now()
        ORDER BY c.next_check_at,c.org_id,c.doc_id LIMIT 1 FOR UPDATE OF c SKIP LOCKED)
        UPDATE rejected_trade_correction c SET attempt_id=$1,next_check_at=clock_timestamp()+interval '1 minute' FROM due
        WHERE (c.org_id,c.doc_id)=(due.org_id,due.doc_id)
        RETURNING c.org_id,c.doc_id,c.original_posting_id,c.original_version,c.rejected_event_id,due.current_event_id,due.receipt")
        .bind(attempt).fetch_optional(db).await?;
    let Some(work) = work else {
        return Ok(false);
    };
    if !clock.healthy() {
        return Ok(false);
    }
    let proof = work.confirm(channel).await;
    if !clock.healthy() {
        return Ok(false);
    }
    let (time, watermark) = proof.unzip();
    sqlx::query("UPDATE rejected_trade_correction c SET checked_at=$4,source_watermark=$5,
        proof_status=CASE WHEN $5::text IS NULL THEN 'unconfirmed' ELSE 'verified' END,next_check_at=now()+interval '1 minute'
        WHERE org_id=$1 AND doc_id=$2 AND attempt_id=$3 AND EXISTS(SELECT FROM stock_doc WHERE org_id=$1 AND id=$2 AND status='approved')")
        .bind(work.org_id).bind(work.doc_id).bind(attempt).bind(time).bind(watermark).execute(db).await?;
    Ok(true)
}
