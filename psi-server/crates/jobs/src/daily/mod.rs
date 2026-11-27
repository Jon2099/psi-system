use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(FromRow)]
struct Bucket {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    quality: String,
    first: NaiveDate,
    closed: NaiveDate,
}
#[derive(FromRow)]
struct Closing {
    day: NaiveDate,
    quantity: String,
    value: i64,
    watermark: Option<Uuid>,
    watermark_at: Option<DateTime<Utc>>,
}
struct Calculation {
    bucket: Bucket,
    markers: Vec<(NaiveDate, i64)>,
    rows: Vec<Closing>,
}

async fn calculate(db: &PgPool, org: Uuid) -> sqlx::Result<Option<Calculation>> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let bucket:Option<Bucket>=sqlx::query_as("SELECT b.id,b.warehouse_id,b.sku_id,b.lot_id,b.quality,r.business_date AS first,
        (now() AT TIME ZONE w.timezone)::date-1 AS closed FROM report_dirty r JOIN warehouse w ON (w.org_id,w.id)=(r.org_id,r.warehouse_id)
        JOIN stock_balance b ON (b.org_id,b.warehouse_id,b.sku_id,b.lot_id,b.quality)=(r.org_id,r.warehouse_id,r.sku_id,r.lot_id,r.quality)
        WHERE r.org_id=$1 AND r.business_date<(now() AT TIME ZONE w.timezone)::date ORDER BY r.business_date,b.id LIMIT 1")
        .bind(org).fetch_optional(&mut *tx).await?;
    let Some(b) = bucket else {
        tx.commit().await?;
        return Ok(None);
    };
    let markers:Vec<(NaiveDate,i64)>=sqlx::query_as("SELECT business_date,version FROM report_dirty
        WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND lot_id=$4 AND quality=$5 AND business_date<=$6 ORDER BY business_date")
        .bind(org).bind(b.warehouse_id).bind(b.sku_id).bind(b.lot_id).bind(&b.quality).bind(b.closed).fetch_all(&mut *tx).await?;
    let days = markers.iter().map(|m| m.0).collect::<Vec<_>>();
    let rows = sqlx::query_as(include_str!("rebuild.sql"))
        .bind(org)
        .bind(b.id)
        .bind(b.warehouse_id)
        .bind(b.sku_id)
        .bind(b.lot_id)
        .bind(&b.quality)
        .bind(b.first)
        .bind(b.closed)
        .bind(days)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(Calculation {
        bucket: b,
        markers,
        rows,
    }))
}

async fn publish(
    db: &PgPool,
    org: Uuid,
    lease: Uuid,
    calc: Option<Calculation>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let owner=sqlx::query("SELECT 1 FROM job_schedule WHERE org_id=$1 AND job_name='inventory_daily_balance' AND lease_id=$2 AND lease_until>clock_timestamp() FOR UPDATE")
        .bind(org).bind(lease).fetch_optional(&mut *tx).await?;
    if owner.is_none() {
        return Ok(false);
    }
    let worked = calc.is_some();
    if let Some(Calculation {
        bucket: b,
        markers,
        rows,
    }) = calc
    {
        let mut days = Vec::new();
        let mut quantities = Vec::new();
        let mut values = Vec::new();
        let mut ids = Vec::new();
        let mut times = Vec::new();
        for r in rows {
            days.push(r.day);
            quantities.push(r.quantity);
            values.push(r.value);
            ids.push(r.watermark);
            times.push(r.watermark_at);
        }
        sqlx::query("INSERT INTO inventory_daily_balance(org_id,warehouse_id,sku_id,lot_id,quality,business_date,on_hand,value,entry_watermark,watermark_at,computed_at)
            SELECT $1,$2,$3,$4,$5,x.day,x.qty::qty,x.cents,x.id,x.posted_at,now()
            FROM unnest($6::date[],$7::text[],$8::bigint[],$9::uuid[],$10::timestamptz[]) x(day,qty,cents,id,posted_at) ORDER BY x.day
            ON CONFLICT(org_id,business_date,warehouse_id,sku_id,lot_id,quality) DO UPDATE SET on_hand=excluded.on_hand,value=excluded.value,
            entry_watermark=excluded.entry_watermark,watermark_at=excluded.watermark_at,computed_at=excluded.computed_at")
            .bind(org).bind(b.warehouse_id).bind(b.sku_id).bind(b.lot_id).bind(&b.quality).bind(days).bind(quantities).bind(values).bind(ids).bind(times)
            .execute(&mut *tx).await?;
        let (days, versions): (Vec<_>, Vec<_>) = markers.into_iter().unzip();
        sqlx::query("DELETE FROM report_dirty r USING unnest($6::date[],$7::bigint[]) m(day,version)
            WHERE r.org_id=$1 AND r.warehouse_id=$2 AND r.sku_id=$3 AND r.lot_id=$4 AND r.quality=$5 AND r.business_date=m.day AND r.version=m.version")
            .bind(org).bind(b.warehouse_id).bind(b.sku_id).bind(b.lot_id).bind(&b.quality).bind(days).bind(versions).execute(&mut *tx).await?;
    }
    let done=sqlx::query("UPDATE job_schedule SET lease_id=NULL,lease_until=NULL,last_status=$3,last_finished_at=clock_timestamp(),
        next_run_at=clock_timestamp(),last_error=NULL WHERE org_id=$1 AND job_name='inventory_daily_balance' AND lease_id=$2 AND lease_until>clock_timestamp()")
        .bind(org).bind(lease).bind(if worked{"succeeded"}else{"skipped"}).execute(&mut *tx).await?;
    if done.rows_affected() != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(worked)
}
pub async fn project_next(db: &PgPool) -> sqlx::Result<bool> {
    let lease = Uuid::now_v7();
    let org: Option<Uuid> = sqlx::query_scalar(include_str!("claim.sql"))
        .bind(lease)
        .fetch_optional(db)
        .await?;
    let Some(org) = org else { return Ok(false) };
    let result = async {
        let calc = calculate(db, org).await?;
        publish(db, org, lease, calc).await
    }
    .await;
    if let Err(ref error) = result {
        let code = error
            .as_database_error()
            .and_then(|d| d.code())
            .map(|s| s.into_owned())
            .unwrap_or_else(|| "projection_error".into());
        sqlx::query("UPDATE job_schedule SET last_status='failed',last_error=$3,last_finished_at=clock_timestamp(),lease_id=NULL,lease_until=NULL,
            next_run_at=clock_timestamp()+interval '30 seconds' WHERE org_id=$1 AND job_name='inventory_daily_balance' AND lease_id=$2")
            .bind(org).bind(lease).bind(code).execute(db).await?;
    }
    result
}

#[cfg(test)]
mod tests;
