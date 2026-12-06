use crate::{audit, error::Error};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn prepare_audit_partitions(db: &PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "SELECT prepare_finance_audit_partitions((clock_timestamp() AT TIME ZONE 'UTC')::date)",
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn prune_command_receipts(db: &PgPool) -> anyhow::Result<u64> {
    let mut tx = db.begin().await?;
    let count = sqlx::query("WITH old AS (
        SELECT org_id,actor_id,operation,idempotency_key FROM finance_command
        WHERE created_at < now()-interval '180 days' ORDER BY created_at
        LIMIT 10000 FOR UPDATE SKIP LOCKED
    ) DELETE FROM finance_command c USING old
      WHERE (c.org_id,c.actor_id,c.operation,c.idempotency_key)=(old.org_id,old.actor_id,old.operation,old.idempotency_key)")
        .execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(count)
}

/// Compare the two balance caches against their committed business records.
pub async fn check_balances(db: &PgPool, org: Uuid) -> anyhow::Result<Value> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let rows: Vec<(Uuid,i64,i64,i64,i64)> = sqlx::query_as("WITH allocation_delta AS (
        SELECT endpoint, sum(CASE WHEN reverses_allocation_id IS NULL THEN amount_minor ELSE -amount_minor END)::bigint AS total
        FROM allocation, LATERAL unnest(ARRAY[debit_item_id,credit_item_id]) AS ends(endpoint)
        WHERE org_id=$1 GROUP BY endpoint
    ), fund_holds AS (
        SELECT item_id,sum(amount_minor)::bigint AS total FROM instruction_hold
        WHERE org_id=$1 AND status='held' GROUP BY item_id
    )
    SELECT i.id,i.applied_minor,i.held_minor,coalesce(a.total,0),coalesce(h.total,0)
    FROM clearing_item i
    LEFT JOIN allocation_delta a ON a.endpoint=i.id LEFT JOIN fund_holds h ON h.item_id=i.id
    WHERE i.org_id=$1 AND (i.applied_minor<>coalesce(a.total,0) OR i.held_minor<>coalesce(h.total,0))")
        .bind(org).fetch_all(&mut *tx).await?;
    for (item, applied, held, expected_applied, expected_held) in &rows {
        for (field, expected, actual) in [
            ("applied", expected_applied, applied),
            ("held", expected_held, held),
        ] {
            if expected == actual {
                continue;
            }
            let reference = format!("{item}:{field}");
            sqlx::query("INSERT INTO reconciliation_difference
                (org_id,id,statement_date,source,reference,currency,reason_code,expected_minor,actual_minor)
                VALUES ($1,$2,(clock_timestamp() AT TIME ZONE 'Asia/Shanghai')::date,'ledger',$3,'CNY','BALANCE_CACHE_MISMATCH',$4,$5)
                ON CONFLICT DO NOTHING").bind(org).bind(Uuid::now_v7()).bind(reference).bind(expected).bind(actual)
                .execute(&mut *tx).await?;
        }
    }
    if !rows.is_empty() {
        audit(
            &mut tx,
            org,
            None,
            "maintenance.balance_mismatch",
            None,
            json!({"items":rows.len()}),
        )
        .await
        .map_err(|error: Error| anyhow::anyhow!(error.code))?;
    }
    tx.commit().await?;
    Ok(json!({"org_id":org,"mismatched_items":rows.len()}))
}

pub async fn archive_events(db: &PgPool) -> anyhow::Result<Value> {
    let mut tx = db.begin().await?;
    let inbox = sqlx::query(
        "WITH candidates AS (
        SELECT producer,event_id,envelope FROM finance_inbox
        WHERE status='applied' AND archived_at IS NULL AND applied_at<now()-interval '90 days'
        ORDER BY applied_at,event_id LIMIT 1000 FOR UPDATE SKIP LOCKED
    ), preserved AS (
        INSERT INTO finance_archive.inbox (producer,event_id,envelope)
        SELECT producer,event_id,envelope FROM candidates RETURNING producer,event_id,archived_at
    ) UPDATE finance_inbox e SET envelope=NULL,archived_at=p.archived_at FROM preserved p
      WHERE e.producer=p.producer AND e.event_id=p.event_id",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let outbox = sqlx::query(
        "WITH candidates AS (
        SELECT org_id,event_id,payload FROM finance_outbox
        WHERE delivered_at<now()-interval '90 days' AND archived_at IS NULL
        ORDER BY delivered_at,event_id LIMIT 1000 FOR UPDATE SKIP LOCKED
    ), preserved AS (
        INSERT INTO finance_archive.outbox (org_id,event_id,payload)
        SELECT org_id,event_id,payload FROM candidates RETURNING org_id,event_id,archived_at
    ) UPDATE finance_outbox e SET payload=NULL,archived_at=p.archived_at FROM preserved p
      WHERE e.org_id=p.org_id AND e.event_id=p.event_id",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(json!({"inbox":inbox,"outbox":outbox}))
}

pub async fn replay_inbox(db: &PgPool, org: Uuid, id: Uuid, reason: &str) -> anyhow::Result<Value> {
    let reason = reason.trim();
    anyhow::ensure!(
        !reason.is_empty() && reason.chars().count() <= 500,
        "a reason of 1 to 500 characters is required"
    );
    let mut tx = db.begin().await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM finance_inbox
        WHERE org_id=$1 AND event_id=$2 AND producer='psi' FOR UPDATE",
    )
    .bind(org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(status) = status else {
        anyhow::bail!("inbox event not found");
    };
    if status == "dead" {
        sqlx::query(
            "UPDATE finance_inbox SET status='pending',attempts=0,next_attempt_at=now(),
            dead_at=NULL,dead_reason=NULL,lease_id=NULL,lease_until=NULL
            WHERE org_id=$1 AND event_id=$2 AND producer='psi'",
        )
        .bind(org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        audit(
            &mut tx,
            org,
            None,
            "maintenance.inbox_replay",
            Some(id),
            json!({"reason":reason}),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error.code))?;
    }
    tx.commit().await?;
    Ok(json!({"event_id":id,"status":if status=="dead" {"pending"} else {&status}}))
}

pub async fn replay_outbox(
    db: &PgPool,
    org: Uuid,
    id: Uuid,
    reason: &str,
) -> anyhow::Result<Value> {
    let reason = reason.trim();
    anyhow::ensure!(
        !reason.is_empty() && reason.chars().count() <= 500,
        "a reason of 1 to 500 characters is required"
    );
    let mut tx = db.begin().await?;
    let status: Option<(bool, bool)> = sqlx::query_as(
        "SELECT delivered_at IS NOT NULL,dead_at IS NOT NULL FROM finance_outbox
        WHERE org_id=$1 AND event_id=$2 AND destination='psi' FOR UPDATE",
    )
    .bind(org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((delivered, dead)) = status else {
        anyhow::bail!("PSI outbox event not found");
    };
    if dead {
        sqlx::query(
            "UPDATE finance_outbox SET attempts=0,next_attempt_at=now(),
            dead_at=NULL,dead_reason=NULL,last_error=NULL
            WHERE org_id=$1 AND event_id=$2",
        )
        .bind(org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        audit(
            &mut tx,
            org,
            None,
            "maintenance.outbox_replay",
            Some(id),
            json!({"reason":reason}),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error.code))?;
    }
    tx.commit().await?;
    Ok(json!({"event_id":id,"status":if delivered {"delivered"} else {"pending"}}))
}
