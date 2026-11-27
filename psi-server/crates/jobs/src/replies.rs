use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Incoming {
    event_id: Uuid,
    org_id: Uuid,
    aggregate_id: Uuid,
    aggregate_version: i64,
    event_type: String,
    payload: Value,
    correlation_id: String,
}
#[derive(Deserialize)]
struct Entry {
    line_id: Uuid,
    entry_id: Uuid,
    amount_minor: String,
    currency: String,
    entry_type: String,
    #[serde(rename = "booked_at")]
    _booked_at: DateTime<Utc>,
}
#[derive(Deserialize)]
struct Rejection {
    code: String,
    message: String,
    #[serde(rename = "rejected_at")]
    _rejected_at: DateTime<Utc>,
    line_id: Option<Uuid>,
}

enum Outcome {
    Booked(Vec<Entry>),
    NeedsReview(String),
    Invalid,
}

async fn validate(db: &mut PgConnection, row: &Incoming) -> sqlx::Result<Outcome> {
    let head:Option<(String,String,i64,Option<i64>,String)>=sqlx::query_as("SELECT trade_type,currency,aggregate_version,finance_reply_version,finance_status FROM trade_posting
        WHERE org_id=$1 AND posting_id=$2 FOR UPDATE").bind(row.org_id).bind(row.aggregate_id).fetch_optional(&mut *db).await?;
    let Some((trade, currency, version, prev, state)) = head else {
        return Ok(Outcome::Invalid);
    };
    if version != row.aggregate_version
        || version <= prev.unwrap_or(0)
        || state != "pending"
        || row.payload["posting_id"] != json!(row.aggregate_id)
        || row.payload["aggregate_version"] != json!(version)
    {
        return Ok(Outcome::Invalid);
    }
    if row.event_type == "FinanceEntryRejected.v1" {
        let Ok(reject) = serde_json::from_value::<Rejection>(row.payload.clone()) else {
            return Ok(Outcome::Invalid);
        };
        if reject.line_id.is_some()
            || reject.code.trim().is_empty()
            || reject.message.trim().is_empty()
        {
            return Ok(Outcome::Invalid);
        }
        return Ok(Outcome::NeedsReview(reject.code));
    }
    if row.event_type != "FinanceEntryPosted.v1" {
        return Ok(Outcome::Invalid);
    }
    let Ok(entries) = serde_json::from_value::<Vec<Entry>>(row.payload["entries"].clone()) else {
        return Ok(Outcome::Invalid);
    };
    let expected:Vec<(Uuid,i64)>=sqlx::query_as("SELECT doc_line_id,amount_minor FROM trade_line WHERE org_id=$1 AND posting_id=$2 ORDER BY doc_line_id FOR UPDATE")
        .bind(row.org_id).bind(row.aggregate_id).fetch_all(&mut *db).await?;
    let mut amounts: BTreeMap<_, _> = expected.into_iter().collect();
    let mut ids = BTreeSet::new();
    if entries.is_empty() || entries.len() != amounts.len() {
        return Ok(Outcome::Invalid);
    }
    for e in &entries {
        let Some(value) = amounts.remove(&e.line_id) else {
            return Ok(Outcome::Invalid);
        };
        if e.entry_id.is_nil()
            || !ids.insert(e.entry_id)
            || e.amount_minor.parse::<i64>() != Ok(value)
            || e.currency != currency
            || e.entry_type != trade
        {
            return Ok(Outcome::Invalid);
        }
    }
    Ok(Outcome::Booked(entries))
}

pub async fn apply_next(db: &PgPool) -> sqlx::Result<bool> {
    let lease = Uuid::now_v7();
    let next:Option<Incoming>=sqlx::query_as("WITH due AS (
        SELECT i.org_id,i.event_id FROM consumer_inbox i LEFT JOIN consumer_inbox_progress p
        ON (p.org_id,p.producer,p.aggregate_id)=(i.org_id,i.producer,i.aggregate_id)
        WHERE i.producer='finance' AND i.status='pending' AND i.next_attempt_at<=now() AND (i.lease_until IS NULL OR i.lease_until<=now())
          AND i.aggregate_version=coalesce(p.applied_version,0)+1 ORDER BY i.next_attempt_at,i.event_id LIMIT 1 FOR UPDATE OF i SKIP LOCKED)
        UPDATE consumer_inbox i SET lease_id=$1,lease_until=now()+interval '30 seconds',attempts=attempts+1 FROM due
        WHERE i.producer='finance' AND i.org_id=due.org_id AND i.event_id=due.event_id RETURNING i.*").bind(lease).fetch_optional(db).await?;
    let Some(row) = next else {
        return Ok(false);
    };
    if let Err(err) = apply(db, &row, lease).await {
        sqlx::query("UPDATE consumer_inbox SET lease_id=NULL,lease_until=NULL,next_attempt_at=now()+interval '30 seconds',
            last_error='PROCESSING_FAILED',status=CASE WHEN attempts>=20 THEN 'dead' ELSE 'pending' END,
            processed_at=CASE WHEN attempts>=20 THEN now() END,dead_at=CASE WHEN attempts>=20 THEN now() END,
            dead_reason=CASE WHEN attempts>=20 THEN 'PROCESSING_FAILED' END
            WHERE producer='finance' AND org_id=$1 AND event_id=$2 AND lease_id=$3 AND lease_until>now()")
            .bind(row.org_id).bind(row.event_id).bind(lease).execute(db).await?;
        return Err(err);
    }
    Ok(true)
}

async fn apply(db: &PgPool, row: &Incoming, lease: Uuid) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let owned=sqlx::query("SELECT event_id FROM consumer_inbox WHERE producer='finance' AND org_id=$1 AND event_id=$2 AND lease_id=$3 AND lease_until>clock_timestamp() AND status='pending' FOR UPDATE")
        .bind(row.org_id).bind(row.event_id).bind(lease).fetch_optional(&mut *tx).await?.is_some();
    if !owned {
        return Ok(());
    }
    sqlx::query("INSERT INTO consumer_inbox_progress(producer,org_id,aggregate_id) VALUES('finance',$1,$2) ON CONFLICT DO NOTHING")
        .bind(row.org_id).bind(row.aggregate_id).execute(&mut *tx).await?;
    let prev:i64=sqlx::query_scalar("SELECT applied_version FROM consumer_inbox_progress WHERE producer='finance' AND org_id=$1 AND aggregate_id=$2 FOR UPDATE")
        .bind(row.org_id).bind(row.aggregate_id).fetch_one(&mut *tx).await?;
    if prev != row.aggregate_version - 1 {
        return Ok(());
    }
    let outcome = validate(&mut tx, row).await?;
    let result = match outcome {
        Outcome::Invalid => None,
        Outcome::NeedsReview(code) => Some(("needs_review", Some(code))),
        Outcome::Booked(entries) => {
            for entry in entries {
                sqlx::query("UPDATE trade_line SET finance_entry_id=$4 WHERE org_id=$1 AND posting_id=$2 AND doc_line_id=$3")
                    .bind(row.org_id).bind(row.aggregate_id).bind(entry.line_id).bind(entry.entry_id).execute(&mut *tx).await?;
            }
            Some(("booked", None))
        }
    };
    let valid = result.is_some();
    if let Some((state, err)) = result {
        sqlx::query("UPDATE trade_posting SET finance_status=$3,finance_reply_event_id=$4,finance_reply_version=$5,finance_error=$6
            WHERE org_id=$1 AND posting_id=$2").bind(row.org_id).bind(row.aggregate_id).bind(state)
            .bind(row.event_id).bind(row.aggregate_version).bind(err).execute(&mut *tx).await?;
        sqlx::query("UPDATE consumer_inbox_progress SET applied_version=$3,updated_at=now() WHERE producer='finance' AND org_id=$1 AND aggregate_id=$2")
            .bind(row.org_id).bind(row.aggregate_id).bind(row.aggregate_version).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,after_summary,result,request_id,correlation_id,occurred_at)
        VALUES($1,$2,'psi-worker','finance.receipt','posting',$3,$4,$5,$6,$7,now())")
        .bind(row.org_id).bind(Uuid::now_v7()).bind(row.aggregate_id).bind(json!({"event_id":row.event_id,"type":row.event_type,"version":row.aggregate_version}))
        .bind(if valid{"succeeded"}else{"failed"}).bind(row.event_id.to_string()).bind(&row.correlation_id).execute(&mut *tx).await?;
    let saved=sqlx::query("UPDATE consumer_inbox SET status=CASE WHEN $4 THEN 'applied' ELSE 'rejected' END,processed_at=now(),
        applied_at=CASE WHEN $4 THEN now() END,last_error=CASE WHEN NOT $4 THEN 'REPLY_MISMATCH' END,lease_id=NULL,lease_until=NULL
        WHERE producer='finance' AND org_id=$1 AND event_id=$2 AND lease_id=$3 AND lease_until>clock_timestamp()")
        .bind(row.org_id).bind(row.event_id).bind(lease).bind(valid).execute(&mut *tx).await?;
    if saved.rows_affected() == 0 {
        return Ok(());
    }
    tx.commit().await?;
    tracing::info!(event_id=%row.event_id,posting_id=%row.aggregate_id,aggregate_version=row.aggregate_version,
        correlation_id=%row.correlation_id,applied=valid,"finance reply processed");
    Ok(())
}
