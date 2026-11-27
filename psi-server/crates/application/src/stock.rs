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
