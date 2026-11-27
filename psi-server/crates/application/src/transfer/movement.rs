use super::{Posting, Route};
use crate::command::{Error, Result};
use sqlx::PgConnection;
use uuid::Uuid;

impl Route {
    pub(super) async fn bucket(
        &self,
        db: &mut PgConnection,
        org: Uuid,
        warehouse: Uuid,
        quality: &str,
    ) -> Result<Uuid> {
        sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality)
            VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (org_id,warehouse_id,sku_id,lot_id,quality) DO NOTHING")
            .bind(org).bind(Uuid::now_v7()).bind(warehouse).bind(self.sku).bind(self.lot).bind(&self.mode).bind(quality).execute(&mut *db).await?;
        Ok(sqlx::query_scalar("SELECT id FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND lot_id=$4 AND quality=$5")
            .bind(org).bind(warehouse).bind(self.sku).bind(self.lot).bind(quality).fetch_one(db).await?)
    }
}

// Charge the difference between cumulative rounded costs. This also clears the last cent on the final portion.
pub(crate) async fn consume(
    db: &mut PgConnection,
    org: Uuid,
    line: Uuid,
    bucket: Uuid,
    qty: &str,
    action: &str,
) -> Result<i64> {
    let cost = sqlx::query_scalar::<_, i64>(include_str!("consume.sql"))
        .bind(org)
        .bind(line)
        .bind(bucket)
        .bind(qty)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Insufficient)?;
    sqlx::query(
        "UPDATE transfer_line SET version=version+1,
        received=received+CASE WHEN $4='receive' THEN $3::text::qty ELSE 0 END,
        sent_back=sent_back+CASE WHEN $4='send_back' THEN $3::text::qty ELSE 0 END,
        lost=lost+CASE WHEN $4='loss' THEN $3::text::qty ELSE 0 END
        WHERE org_id=$1 AND dispatch_line_id=$2",
    )
    .bind(org)
    .bind(line)
    .bind(qty)
    .bind(action)
    .execute(db)
    .await?;
    Ok(cost)
}

impl Posting {
    pub(super) async fn move_into(
        &self,
        db: &mut PgConnection,
        line: Uuid,
        source: Uuid,
        target: Uuid,
        qty: &str,
        cost: i64,
    ) -> Result<()> {
        sqlx::query("UPDATE stock_balance SET on_hand=on_hand+$3::text::qty,value=value+$4 WHERE org_id=$1 AND id=$2")
            .bind(self.org).bind(target).bind(qty).bind(cost).execute(&mut *db).await?;
        // Materialize both independent endpoints on the immutable posted line.
        sqlx::query("UPDATE stock_doc_line l SET source_bucket_id=$3,target_bucket_id=$4,target_quality=b.quality,quality_reason='transfer'
            FROM stock_balance b WHERE l.org_id=$1 AND l.id=$2 AND (b.org_id,b.id)=(l.org_id,$4)")
            .bind(self.org).bind(line).bind(source).bind(target).execute(&mut *db).await?;
        sqlx::query("WITH legs AS (
            INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            SELECT b.org_id,v.id,$2,$3,$4,v.leg,b.id,b.warehouse_id,b.quality,b.sku_id,b.lot_id,v.sign*$9::text::qty,v.sign*$10::bigint,$11
            FROM (VALUES ($5::uuid,$7::uuid,1, -1),($6::uuid,$8::uuid,2,1)) v(bucket,id,leg,sign)
            JOIN stock_balance b ON b.org_id=$1 AND b.id=v.bucket ORDER BY v.leg
            RETURNING org_id,doc_id,warehouse_id,sku_id,lot_id,quality)
            INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality)
            SELECT e.org_id,d.business_date,e.warehouse_id,e.sku_id,e.lot_id,e.quality FROM legs e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(self.org).bind(self.id).bind(self.doc).bind(line).bind(source).bind(target).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(qty).bind(cost).bind(self.time).execute(db).await?;
        Ok(())
    }
}
