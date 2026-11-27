use chrono::{DateTime, Utc};
use psi_grpc::{
    finance::{
        TradeReceiptEvidence, TradeReceiptRequest,
        trade_reconciliation_service_client::TradeReconciliationServiceClient,
    },
    inbox::accept_finance_receipt,
    integration::{EventEnvelope, event_inbox_client::EventInboxClient},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use tonic::{Request, transport::Channel};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Work {
    org_id: Uuid,
    posting_id: Uuid,
    aggregate_version: i64,
    event_id: Uuid,
}
fn request<T>(body: T) -> Request<T> {
    let mut req = Request::new(body);
    req.set_timeout(Duration::from_secs(5));
    req
}
#[derive(sqlx::FromRow)]
struct OriginalEnvelope {
    event_type: String,
    occurred_at: DateTime<Utc>,
    correlation_id: String,
    payload: Option<Value>,
    envelope_hash: Vec<u8>,
}
impl Work {
    async fn inspect(
        &self,
        db: &PgPool,
        channel: Channel,
        clock: &psi_clock::Clock,
    ) -> sqlx::Result<(&'static str, Value)> {
        let result = TradeReconciliationServiceClient::new(channel.clone())
            .get_receipt(request(TradeReceiptRequest {
                org_id: self.org_id.to_string(),
                posting_id: self.posting_id.to_string(),
                aggregate_version: self.aggregate_version,
            }))
            .await;
        let Ok(reply) = result else {
            return Ok(("finance_unconfirmed", Value::Null));
        };
        let reply = reply.into_inner();
        let mut evidence = json!({"status":reply.status,"read_at":reply.read_at,"source_watermark":reply.source_watermark,
            "received_event_id":reply.received_event_id,"reply_event_id":reply.receipt.as_ref().map(|r|&r.event_id),"dead_reason":reply.dead_reason});
        if reply.org_id != self.org_id.to_string()
            || reply.posting_id != self.posting_id.to_string()
            || reply.aggregate_version != self.aggregate_version
            || reply.source_watermark.is_empty()
            || reply.read_at.parse::<DateTime<Utc>>().is_err()
        {
            return Ok(("scope_mismatch", json!({"expected_event_id":self.event_id})));
        }
        if reply.status == "missing"
            && reply.received_event_id.is_empty()
            && reply.receipt.is_none()
            && reply.lines.is_empty()
        {
            return Ok((self.resend(db, channel, clock).await?, evidence));
        }
        if reply.received_event_id != self.event_id.to_string() {
            return Ok(("source_event_mismatch", evidence));
        }
        let kind = match reply.status.as_str() {
            "pending" if reply.receipt.is_none() => return Ok(("finance_pending", evidence)),
            "dead" if reply.receipt.is_none() => return Ok(("finance_dead", evidence)),
            "booked" => "FinanceEntryPosted.v1",
            "rejected" if reply.lines.is_empty() => "FinanceEntryRejected.v1",
            _ => return Ok(("receipt_mismatch", evidence)),
        };
        if kind == "FinanceEntryPosted.v1"
            && let Some(lines) = self.line_difference(db, &reply).await?
        {
            evidence["lines"] = lines;
            return Ok(("trade_line_mismatch", evidence));
        }
        let Some(original) = reply.receipt else {
            return Ok(("receipt_missing", evidence));
        };
        let payload: Value = serde_json::from_slice(&original.payload_json).unwrap_or(Value::Null);
        if original.event_type != kind
            || payload["posting_id"] != self.posting_id.to_string()
            || payload["aggregate_version"] != self.aggregate_version
            || payload["correlation_id"] != original.correlation_id
        {
            return Ok(("receipt_mismatch", evidence));
        }
        let envelope = EventEnvelope {
            org_id: reply.org_id,
            aggregate_id: reply.posting_id,
            aggregate_version: self.aggregate_version,
            producer: "finance".into(),
            event_id: original.event_id,
            r#type: original.event_type,
            occurred_at: original.occurred_at,
            correlation_id: original.correlation_id,
            payload_json: original.payload_json,
        };
        if !clock.healthy() {
            return Ok(("clock_untrusted", evidence));
        }
        let state = match accept_finance_receipt(db, self.org_id, envelope).await {
            Ok(_) => "receipt_recovered",
            Err(s) if s.code() == tonic::Code::AlreadyExists => "receipt_conflict",
            Err(_) => "receipt_unconfirmed",
        };
        Ok((state, evidence))
    }
    async fn line_difference(
        &self,
        db: &PgPool,
        reply: &TradeReceiptEvidence,
    ) -> sqlx::Result<Option<Value>> {
        let expected:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('line_id',l.doc_line_id,
            'order_line_id',coalesce(l.purchase_line_id,l.sales_line_id),'original_line_id',coalesce(l.original_line_id::text,''),
            'currency',t.currency,'entry_type',t.trade_type,'amount_minor',l.amount_minor,'cost_minor',l.cost_minor)
            FROM trade_line l JOIN trade_posting t USING(org_id,posting_id) WHERE l.org_id=$1 AND l.posting_id=$2 ORDER BY l.doc_line_id")
            .bind(self.org_id).bind(self.posting_id).fetch_all(db).await?;
        let mut lines: Vec<_> = reply.lines.iter().collect();
        lines.sort_by_key(|l| &l.line_id);
        let actual: Vec<_> = lines
            .iter()
            .map(|l| {
                json!({"line_id":l.line_id,"order_line_id":l.order_line_id,
            "original_line_id":l.original_line_id,"currency":l.currency,"entry_type":l.entry_type,
            "amount_minor":l.amount_minor,"cost_minor":l.cost_minor})
            })
            .collect();
        let payload = reply
            .receipt
            .as_ref()
            .and_then(|r| serde_json::from_slice::<Value>(&r.payload_json).ok());
        let entries = payload.as_ref().and_then(|p| p["entries"].as_array());
        let matches = entries.is_some_and(|entries| {
            let mut entries: Vec<_> = entries.iter().collect();
            entries.sort_by_key(|e| e["line_id"].as_str());
            entries.len() == lines.len()
                && entries.into_iter().zip(lines).all(|(e, l)| {
                    e["line_id"] == l.line_id
                        && e["entry_id"] == l.entry_id
                        && e["amount_minor"]
                            .as_str()
                            .and_then(|s| s.parse::<i64>().ok())
                            == Some(l.amount_minor)
                        && e["currency"] == l.currency
                        && e["entry_type"] == l.entry_type
                })
        });
        Ok((!matches || expected.is_empty() || expected != actual)
            .then(|| json!({"expected":expected,"actual":actual,"receipt_entries":entries})))
    }
    async fn resend(
        &self,
        db: &PgPool,
        channel: Channel,
        clock: &psi_clock::Clock,
    ) -> sqlx::Result<&'static str> {
        let row: Option<OriginalEnvelope>=sqlx::query_as("SELECT o.event_type,o.occurred_at,o.correlation_id,
            coalesce(o.payload,a.payload) AS payload,o.envelope_hash
            FROM outbox o JOIN trade_posting t ON (t.org_id,t.current_event_id)=(o.org_id,o.event_id)
            LEFT JOIN psi_archive.outbox a ON (a.org_id,a.event_id)=(o.org_id,o.event_id)
            WHERE o.org_id=$1 AND o.event_id=$2 AND t.finance_status='pending'")
            .bind(self.org_id).bind(self.event_id).fetch_optional(db).await?;
        let Some(row) = row else {
            return Ok("already_advanced");
        };
        let Some(payload) = row.payload else {
            return Ok("source_archive_required");
        };
        let OriginalEnvelope {
            event_type: kind,
            occurred_at: at,
            correlation_id: correlation,
            envelope_hash: hash,
            ..
        } = row;
        let envelope = json!({"event_id":self.event_id,"type":kind,"org_id":self.org_id,"aggregate_id":self.posting_id,
            "aggregate_version":self.aggregate_version,"occurred_at":at,"correlation_id":correlation,"payload":payload});
        let matches: bool =
            sqlx::query_scalar("SELECT sha256(convert_to($1::jsonb::text,'UTF8'))=$2")
                .bind(envelope)
                .bind(hash)
                .fetch_one(db)
                .await?;
        if !matches {
            return Ok("source_envelope_mismatch");
        }
        let req = EventEnvelope {
            event_id: self.event_id.to_string(),
            r#type: kind,
            producer: "psi".into(),
            org_id: self.org_id.to_string(),
            aggregate_id: self.posting_id.to_string(),
            aggregate_version: self.aggregate_version,
            occurred_at: at.to_rfc3339(),
            correlation_id: correlation,
            payload_json: serde_json::to_vec(&payload).expect("stored JSON"),
        };
        if !clock.healthy() {
            return Ok("clock_untrusted");
        }
        let ok = EventInboxClient::new(channel)
            .deliver(request(req))
            .await
            .is_ok_and(|r| r.into_inner().event_id == self.event_id.to_string());
        Ok(if ok {
            "original_resent"
        } else {
            "delivery_unconfirmed"
        })
    }
}

pub async fn recover_next(
    db: &PgPool,
    channel: Channel,
    clock: &psi_clock::Clock,
) -> sqlx::Result<bool> {
    let attempt = Uuid::now_v7();
    let Some(work) = sqlx::query_as::<_, Work>(include_str!("claim.sql"))
        .bind(attempt)
        .fetch_optional(db)
        .await?
    else {
        return Ok(false);
    };
    if !clock.healthy() {
        return Ok(false);
    }
    let (state, evidence) = work.inspect(db, channel, clock).await?;
    if !clock.healthy() {
        return Ok(false);
    }
    let mut tx = db.begin().await?;
    let updated=sqlx::query("UPDATE trade_receipt_check SET checked_at=now(),result=$5,evidence=$6,next_check_at=now()+interval '5 minutes'
        WHERE org_id=$1 AND posting_id=$2 AND aggregate_version=$3 AND attempt_id=$4")
        .bind(work.org_id).bind(work.posting_id).bind(work.aggregate_version).bind(attempt).bind(state).bind(&evidence).execute(&mut *tx).await?;
    if updated.rows_affected() == 1
        && matches!(
            state,
            "trade_line_mismatch"
                | "source_event_mismatch"
                | "receipt_mismatch"
                | "scope_mismatch"
                | "receipt_conflict"
                | "receipt_missing"
                | "source_envelope_mismatch"
                | "finance_dead"
        )
    {
        sqlx::query("INSERT INTO trade_receipt_discrepancy(org_id,id,posting_id,aggregate_version,reason,evidence_hash,evidence)
            VALUES($1,$2,$3,$4,$5,sha256(convert_to(($6::jsonb-'source_watermark'-'read_at')::text,'UTF8')),$6)
            ON CONFLICT(org_id,posting_id,aggregate_version,reason,evidence_hash) DO NOTHING")
            .bind(work.org_id).bind(Uuid::now_v7()).bind(work.posting_id).bind(work.aggregate_version).bind(state).bind(evidence).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(true)
}
