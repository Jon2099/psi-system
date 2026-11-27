use sqlx::PgPool;
use uuid::Uuid;

pub async fn archive_alert_next(db: &PgPool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let target: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT a.org_id,a.id FROM alert a WHERE a.status='resolved'
            AND a.resolved_at<=now()-interval '1 year'
            AND NOT EXISTS(SELECT FROM alert_delivery d WHERE (d.org_id,d.alert_id)=(a.org_id,a.id)
                AND d.status IN ('pending','sending','failed','review'))
            ORDER BY a.resolved_at,a.org_id,a.id LIMIT 1 FOR UPDATE OF a SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, alert)) = target else {
        return Ok(false);
    };
    // The parent lock prevents new child rows. If another transaction owns a child, try again later.
    let ready: bool = sqlx::query_scalar(
        "WITH locked AS (
            SELECT status FROM alert_delivery WHERE (org_id,alert_id)=($1,$2)
            ORDER BY channel,target_ref FOR UPDATE SKIP LOCKED
        )
        SELECT count(*)=(SELECT count(*) FROM alert_delivery WHERE (org_id,alert_id)=($1,$2))
            AND coalesce(bool_and(status IN ('sent','stopped')),true) FROM locked",
    )
    .bind(org)
    .bind(alert)
    .fetch_one(&mut *tx)
    .await?;
    if !ready {
        return Ok(false);
    }
    sqlx::query(include_str!("alert_evidence.sql"))
        .bind(org)
        .bind(alert)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM alert_delivery WHERE (org_id,alert_id)=($1,$2)")
        .bind(org)
        .bind(alert)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM alert WHERE (org_id,id)=($1,$2)")
        .bind(org)
        .bind(alert)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests;
