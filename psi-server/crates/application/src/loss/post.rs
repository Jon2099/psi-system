use crate::{
    command::{Error, Result},
    stock::lock_scope,
};
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Line {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    bucket_id: Uuid,
    quality: String,
    qty: String,
    dispatch_line_id: Option<Uuid>,
}
pub(super) async fn apply(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    doc: Uuid,
    date: NaiveDate,
) -> Result<Uuid> {
    let rows:Vec<Line>=sqlx::query_as("SELECT l.id,l.warehouse_id,l.sku_id,l.lot_id,b.id AS bucket_id,b.quality,l.base_qty::text AS qty,x.dispatch_line_id
        FROM stock_doc_line l JOIN stock_balance b ON (b.org_id,b.id,b.warehouse_id,b.sku_id,b.lot_id)=(l.org_id,l.loss_bucket_id,l.warehouse_id,l.sku_id,l.lot_id)
        LEFT JOIN transfer_leg x ON (x.org_id,x.doc_line_id)=(l.org_id,l.id) AND x.action='loss'
        WHERE l.org_id=$1 AND l.doc_id=$2 ORDER BY l.line_no").bind(org).bind(doc).fetch_all(&mut *db).await?;
    let transfers = rows
        .iter()
        .filter_map(|r| r.dispatch_line_id)
        .collect::<Vec<_>>();
    if !transfers.is_empty() {
        sqlx::query("SELECT dispatch_line_id FROM transfer_line WHERE org_id=$1 AND dispatch_line_id=ANY($2) ORDER BY dispatch_line_id FOR UPDATE")
            .bind(org).bind(transfers).fetch_all(&mut *db).await?;
    }
    let lots = rows.iter().map(|l| l.lot_id).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(lots)
        .fetch_all(&mut *db)
        .await?;
    for (wh, sku) in rows
        .iter()
        .map(|l| (l.warehouse_id, l.sku_id))
        .collect::<BTreeSet<_>>()
    {
        lock_scope(db, org, wh, sku).await?;
    }
    let buckets = rows.iter().map(|l| l.bucket_id).collect::<Vec<_>>();
    sqlx::query(
        "SELECT id FROM stock_balance WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
    )
    .bind(org)
    .bind(buckets)
    .fetch_all(&mut *db)
    .await?;
    let id = Uuid::now_v7();
    let time:DateTime<Utc>=sqlx::query_scalar("INSERT INTO posting(org_id,id,doc_id,posted_by,posted_at) VALUES($1,$2,$3,$4,clock_timestamp()) RETURNING posted_at")
        .bind(org).bind(id).bind(doc).bind(member).fetch_one(&mut *db).await?;
    for l in rows {
        let cost = if let Some(origin) = l.dispatch_line_id {
            crate::transfer::consume(db, org, origin, l.bucket_id, &l.qty, "loss").await?
        } else {
            sqlx::query_scalar::<_, i64>(include_str!("../issue_cost.sql"))
                .bind(org)
                .bind(l.bucket_id)
                .bind(id)
                .bind(&l.qty)
                .bind(false)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(Error::Insufficient)?
        };
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,-($11::text::qty),-($12::bigint),$13)").bind(org).bind(Uuid::now_v7()).bind(id)
            .bind(doc).bind(l.id).bind(l.bucket_id).bind(l.warehouse_id).bind(&l.quality).bind(l.sku_id).bind(l.lot_id).bind(l.qty).bind(cost).bind(time).execute(&mut *db).await?;
        sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality) VALUES($1,$2,$3,$4,$5,$6)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(org).bind(date).bind(l.warehouse_id).bind(l.sku_id).bind(l.lot_id).bind(l.quality).execute(&mut *db).await?;
    }
    sqlx::query("UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(doc)
        .execute(&mut *db)
        .await?;
    sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(id)
        .execute(db)
        .await?;
    Ok(id)
}
