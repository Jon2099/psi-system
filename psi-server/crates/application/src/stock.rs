use crate::command::{Error, Result};
use sqlx::PgConnection;
use uuid::Uuid;
pub(crate) async fn lock_scope(
    db: &mut PgConnection,
    org: Uuid,
    warehouse: Uuid,
    sku: Uuid,
) -> Result<()> {
    lock_control(db, org, warehouse, sku).await?;
    require_unfrozen(db, org, warehouse, sku).await
}

pub(crate) async fn require_unfrozen(
    db: &mut PgConnection,
    org: Uuid,
    warehouse: Uuid,
    sku: Uuid,
) -> Result<()> {
    let frozen:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM count_scope WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND state='frozen')")
            .bind(org).bind(warehouse).bind(sku).fetch_one(&mut *db).await?;
    if frozen {
        return Err(Error::Frozen);
    }
    Ok(())
}

pub(crate) async fn lock_control(
    db: &mut PgConnection,
    org: Uuid,
    warehouse: Uuid,
    sku: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO stock_control(org_id,warehouse_id,sku_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(org).bind(warehouse).bind(sku).execute(&mut *db).await?;
    sqlx::query(
        "SELECT 1 FROM stock_control WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 FOR UPDATE",
    )
    .bind(org)
    .bind(warehouse)
    .bind(sku)
    .fetch_one(&mut *db)
    .await?;
    Ok(())
}

pub(crate) async fn seal_posting(
    db: &mut PgConnection,
    org: Uuid,
    posting: Uuid,
) -> sqlx::Result<()> {
    sqlx::query(
        "WITH sealed AS (
            UPDATE posting SET sealed_at=clock_timestamp()
            WHERE org_id=$1 AND id=$2 RETURNING org_id,id,doc_id
        )
        INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality)
        SELECT DISTINCT e.org_id,d.business_date,e.warehouse_id,e.sku_id,e.lot_id,e.quality
        FROM sealed p
        JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
        JOIN stock_entry e ON (e.org_id,e.posting_id)=(p.org_id,p.id)
        ORDER BY e.org_id,e.warehouse_id,e.sku_id,e.lot_id,e.quality,d.business_date
        ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date)
        DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at",
    )
    .bind(org)
    .bind(posting)
    .execute(db)
    .await?;
    Ok(())
}
