use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(FromRow, Serialize)]
struct ExpiringLot {
    #[sqlx(default)]
    id: Uuid,
    warehouse_id: Uuid,
    scope_warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    expires_on: NaiveDate,
    business_date: NaiveDate,
    warning_days: i32,
    on_hand: String,
}

async fn publish(
    db: &PgPool,
    org: Uuid,
    lease: Uuid,
    at: DateTime<Utc>,
    channels: Option<&crate::notifications::Dispatcher>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    // Holding this schedule row fences the entire scan, even if the initial
    // claim expires mid-scan. Other workers skip the row until commit.
    let owned: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM job_schedule WHERE org_id=$1
        AND job_name='expiry_scan' AND lease_id=$2 AND lease_until>clock_timestamp() FOR UPDATE",
    )
    .bind(org)
    .bind(lease)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        return Ok(false);
    }
    sqlx::query(include_str!("lots.sql"))
        .bind(org)
        .bind(at)
        .execute(&mut *tx)
        .await?;
    loop {
        let mut lots: Vec<ExpiringLot> = sqlx::query_as("FETCH FORWARD 256 FROM expiry_lots")
            .fetch_all(&mut *tx)
            .await?;
        if lots.is_empty() {
            break;
        }
        for lot in &mut lots {
            lot.id = Uuid::now_v7();
        }
        sqlx::query(include_str!("publish.sql"))
            .bind(org)
            .bind(lease)
            .bind(sqlx::types::Json(lots))
            .bind(at)
            .bind(psi_domain::EXPIRY_ALERT_ROLES)
            .bind(sqlx::types::Json(
                channels.map(|c| c.bindings.as_slice()).unwrap_or_default(),
            ))
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE alert SET last_scan_id=NULL WHERE org_id=$1 AND kind='expiry' AND last_scan_id<>$2",
    )
    .bind(org)
    .bind(lease)
    .execute(&mut *tx)
    .await?;
    let done=sqlx::query("UPDATE job_schedule SET last_status='succeeded',last_error=NULL,last_finished_at=clock_timestamp(),
        lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp()+interval '15 minutes'
        WHERE org_id=$1 AND job_name='expiry_scan' AND lease_id=$2")
        .bind(org).bind(lease).execute(&mut *tx).await?;
    if done.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn scan_next(
    db: &PgPool,
    channels: Option<&crate::notifications::Dispatcher>,
) -> sqlx::Result<bool> {
    let lease = Uuid::now_v7();
    let claim: Option<(Uuid,DateTime<Utc>)> = sqlx::query_as("WITH due AS (
        SELECT org_id FROM job_schedule WHERE job_name='expiry_scan' AND next_run_at<=now()
        AND (lease_until IS NULL OR lease_until<=now()) ORDER BY next_run_at,org_id LIMIT 1 FOR UPDATE SKIP LOCKED)
        UPDATE job_schedule j SET lease_id=$1,lease_until=clock_timestamp()+interval '15 minutes',last_started_at=clock_timestamp()
        FROM due WHERE j.org_id=due.org_id AND j.job_name='expiry_scan' RETURNING j.org_id,j.last_started_at")
        .bind(lease).fetch_optional(db).await?;
    let Some((org, at)) = claim else {
        return Ok(false);
    };
    let result = publish(db, org, lease, at, channels).await;
    if let Err(error) = &result {
        let code = error
            .as_database_error()
            .and_then(|e| e.code())
            .unwrap_or("scan_failed".into());
        sqlx::query("UPDATE job_schedule SET last_status='failed',last_error=$3,last_finished_at=clock_timestamp(),
            lease_id=NULL,lease_until=NULL,next_run_at=clock_timestamp()+interval '30 seconds'
            WHERE org_id=$1 AND job_name='expiry_scan' AND lease_id=$2")
            .bind(org).bind(lease).bind(code.as_ref()).execute(db).await?;
    }
    result
}

// A sent in-app delivery is the durable, member-specific inbox entry returned by the API.
pub async fn deliver_next(db: &PgPool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let delivery:Option<(Uuid,Uuid,String,bool)>=sqlx::query_as("SELECT d.org_id,d.alert_id,d.target_ref,
        (a.status='open' AND EXISTS(SELECT FROM warehouse_grant g JOIN member m ON (m.org_id,m.id)=(g.org_id,g.member_id)
            WHERE (g.org_id,g.warehouse_id)=(a.org_id,a.scope_warehouse_id) AND m.id::text=d.target_ref AND m.enabled
            AND EXISTS(SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id) AND r.role_code=ANY($1)))) AS allowed
        FROM alert_delivery d JOIN alert a ON (a.org_id,a.id)=(d.org_id,d.alert_id)
        WHERE a.kind='expiry' AND d.channel='in_app' AND d.status='pending' ORDER BY d.created_at,d.org_id,d.alert_id,d.target_ref
        LIMIT 1 FOR UPDATE OF a,d SKIP LOCKED").bind(psi_domain::EXPIRY_ALERT_ROLES).fetch_optional(&mut *tx).await?;
    let Some((org, alert, member, allowed)) = delivery else {
        return Ok(false);
    };
    let query = if allowed {
        "UPDATE alert_delivery SET status='sent',sent_at=clock_timestamp(),attempts=attempts+1 WHERE org_id=$1 AND alert_id=$2 AND channel='in_app' AND target_ref=$3"
    } else {
        "DELETE FROM alert_delivery WHERE org_id=$1 AND alert_id=$2 AND channel='in_app' AND target_ref=$3"
    };
    sqlx::query(query)
        .bind(org)
        .bind(alert)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests;
