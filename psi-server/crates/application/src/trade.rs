mod retry;
use crate::command::Command;
use chrono::{DateTime, NaiveDate, Utc};
pub use retry::{Retry, retry};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectedSource {
    pub posting_id: Uuid,
    pub aggregate_version: i64,
    pub rejected_event_id: Uuid,
}

pub(crate) struct Trade {
    pub id: Uuid,
    event: Uuid,
    pub doc: Uuid,
    kind: &'static str,
    partner: Uuid,
    due: NaiveDate,
    pub time: DateTime<Utc>,
    hold_id: Option<Uuid>,
    replaced: Option<RejectedSource>,
}
impl Trade {
    pub fn new(
        doc: Uuid,
        kind: &'static str,
        partner: Uuid,
        due: NaiveDate,
        time: DateTime<Utc>,
    ) -> Self {
        Self {
            id: Uuid::now_v7(),
            event: Uuid::now_v7(),
            doc,
            kind,
            partner,
            due,
            time,
            hold_id: None,
            replaced: None,
        }
    }
    pub fn replacing(mut self, source: Option<RejectedSource>) -> Self {
        self.replaced = source;
        self
    }
    pub fn reversal(
        doc: Uuid,
        partner: Uuid,
        due: NaiveDate,
        time: DateTime<Utc>,
        hold: Uuid,
    ) -> Self {
        Self {
            hold_id: Some(hold),
            ..Self::new(doc, "reversal", partner, due, time)
        }
    }
    pub async fn start(&self, db: &mut PgConnection, org: Uuid, member: Uuid) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO posting(org_id,id,doc_id,posted_at,posted_by) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(org)
        .bind(self.id)
        .bind(self.doc)
        .bind(self.time)
        .bind(member)
        .execute(&mut *db)
        .await?;
        sqlx::query("INSERT INTO trade_posting(org_id,posting_id,doc_id,partner_id,trade_type,currency,due_on,current_event_id,finance_hold_id,supersedes_posting_id)
            VALUES($1,$2,$3,$4,$5,'CNY',$6,$7,$8,$9)").bind(org).bind(self.id).bind(self.doc).bind(self.partner).bind(self.kind).bind(self.due).bind(self.event).bind(self.hold_id).bind(self.replaced.map(|s|s.posting_id)).execute(db).await?;
        Ok(())
    }
    pub async fn seal(
        &self,
        db: &mut PgConnection,
        cmd: &Command<'_>,
        lines: Vec<Value>,
    ) -> sqlx::Result<()> {
        let mut payload = json!({"posting_id":self.id,"doc_id":self.doc,"trade_type":self.kind,"entry_type":self.kind,
            "partner_id":self.partner,"currency":"CNY","due_on":self.due,"lines":lines});
        if let Some(source) = self.replaced {
            payload["supersedes_posting_id"] = json!(source.posting_id);
            payload["supersedes_version"] = json!(source.aggregate_version);
            payload["supersedes_rejection_id"] = json!(source.rejected_event_id);
        }
        if let Some(hold) = self.hold_id {
            payload["hold_id"] = json!(hold);
        }
        enqueue(db, cmd, self.id, self.event, 1, self.time, &payload).await?;
        sqlx::query(
            "UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2",
        )
        .bind(cmd.org)
        .bind(self.doc)
        .execute(&mut *db)
        .await?;
        sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
            .bind(cmd.org)
            .bind(self.id)
            .execute(db)
            .await?;
        Ok(())
    }
}

async fn enqueue(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    posting: Uuid,
    event: Uuid,
    version: i64,
    time: DateTime<Utc>,
    payload: &Value,
) -> sqlx::Result<()> {
    let correlation = cmd
        .correlation_id
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(cmd.request_id);
    let envelope = json!({"event_id":event,"type":"TradePosted.v1","org_id":cmd.org,"aggregate_id":posting,"aggregate_version":version,
        "occurred_at":time,"correlation_id":correlation,"payload":payload});
    sqlx::query("INSERT INTO outbox(org_id,event_id,destination,event_type,aggregate_id,aggregate_version,occurred_at,correlation_id,payload,envelope_hash)
        VALUES($1,$2,'finance','TradePosted.v1',$3,$4,$5,$6,$7,sha256(convert_to($8::jsonb::text,'UTF8')))")
        .bind(cmd.org).bind(event).bind(posting).bind(version).bind(time).bind(correlation).bind(payload).bind(envelope).execute(db).await?;
    Ok(())
}
