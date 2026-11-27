use crate::command::{Error, Result};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Difference {
    scope_id: Uuid,
    bucket_id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    quality: String,
    qty: String,
    gain: bool,
    empty: bool,
    estimated_value_minor: Option<i64>,
}

pub(super) async fn apply(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    doc: Uuid,
    version: i64,
) -> Result<Uuid> {
    let approved:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_doc_approval_history WHERE org_id=$1 AND doc_id=$2 AND doc_version=$3
        AND action='approve' AND reviewed_content=count_review_content($1,$2))").bind(org).bind(doc).bind(version).fetch_one(&mut *db).await?;
    if !approved {
        return Err(Error::State);
    }
    let duplicated:bool=sqlx::query_scalar("WITH changes AS (SELECT r.lot_id,sum(r.actual_qty-r.book_qty) AS delta
        FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id) JOIN lot l ON (l.org_id,l.id)=(r.org_id,r.lot_id)
        WHERE r.org_id=$1 AND s.count_doc_id=$2 AND l.tracking_mode='serial' GROUP BY r.lot_id)
        SELECT EXISTS(SELECT FROM changes c WHERE (SELECT coalesce(sum(b.on_hand),0) FROM stock_balance b WHERE b.org_id=$1 AND b.lot_id=c.lot_id)+c.delta>1)")
        .bind(org).bind(doc).fetch_one(&mut *db).await?;
    if duplicated {
        return Err(Error::SerialConflict);
    }
    let rows:Vec<Difference>=sqlx::query_as("SELECT r.scope_id,r.bucket_id,r.warehouse_id,r.sku_id,r.lot_id,b.quality,
        abs(r.actual_qty-r.book_qty)::qty::text AS qty,r.actual_qty>r.book_qty AS gain,r.book_qty=0 AS empty,r.estimated_value_minor
        FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id)
        JOIN stock_balance b ON (b.org_id,b.id)=(r.org_id,r.bucket_id) WHERE r.org_id=$1 AND s.count_doc_id=$2 AND r.actual_qty<>r.book_qty
        ORDER BY gain,r.bucket_id FOR UPDATE OF b").bind(org).bind(doc).fetch_all(&mut *db).await?;
    let posting = Uuid::now_v7();
    let time:DateTime<Utc>=sqlx::query_scalar("INSERT INTO posting(org_id,id,doc_id,posted_at,posted_by) VALUES($1,$2,$3,clock_timestamp(),$4) RETURNING posted_at")
        .bind(org).bind(posting).bind(doc).bind(member).fetch_one(&mut *db).await?;
    for (index, r) in rows.into_iter().enumerate() {
        if r.gain && r.empty && r.quality == "qualified" {
            let (quality, _, lock): (String, String, bool) =
                sqlx::query_as(include_str!("../receipt/quality.sql"))
                    .bind(org)
                    .bind(r.sku_id)
                    .bind(r.lot_id)
                    .bind(r.warehouse_id)
                    .bind(time)
                    .bind(time)
                    .fetch_one(&mut *db)
                    .await?;
            if quality != "qualified" {
                return Err(Error::State);
            }
            if lock {
                sqlx::query("UPDATE lot SET date_locked_at=$3,version=version+1 WHERE org_id=$1 AND id=$2 AND date_locked_at IS NULL")
                .bind(org).bind(r.lot_id).bind(time).execute(&mut *db).await?;
            }
        }
        let value: i64 = if r.gain {
            sqlx::query_scalar("WITH price AS (SELECT CASE WHEN on_hand=0 THEN $4::bigint
                ELSE div(2*$3::text::qty*value+on_hand,2*on_hand)::bigint END AS cents FROM stock_balance WHERE org_id=$1 AND id=$2)
                UPDATE stock_balance b SET on_hand=b.on_hand+$3::text::qty,value=b.value+price.cents FROM price
                WHERE b.org_id=$1 AND b.id=$2 AND price.cents IS NOT NULL RETURNING price.cents").bind(org).bind(r.bucket_id).bind(&r.qty)
                .bind(r.estimated_value_minor).fetch_optional(&mut *db).await?.ok_or(Error::State)?
        } else {
            -sqlx::query_scalar::<_, i64>(include_str!("../issue_cost.sql"))
                .bind(org)
                .bind(r.bucket_id)
                .bind(posting)
                .bind(&r.qty)
                .bind(false)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(Error::Insufficient)?
        };
        let line = Uuid::now_v7();
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,
            base_per_unit,sku_description,tracking_mode,input_value_minor,target_quality,quality_reason)
            SELECT $1,$2,$3,$4,$5,id,$7,$8::text::qty,base_unit,$8::text::qty,1,name,tracking_mode,$9,
            CASE WHEN $10 THEN $11::text END,CASE WHEN $10 THEN 'count_gain' END FROM sku WHERE org_id=$1 AND id=$6")
            .bind(org).bind(line).bind(doc).bind(i32::try_from(index+1).map_err(|_|Error::Invalid)?).bind(r.warehouse_id).bind(r.sku_id)
            .bind(r.lot_id).bind(&r.qty).bind(r.estimated_value_minor).bind(r.gain).bind(&r.quality).execute(&mut *db).await?;
        sqlx::query("UPDATE count_result SET adjustment_line_id=$4 WHERE org_id=$1 AND scope_id=$2 AND bucket_id=$3")
            .bind(org).bind(r.scope_id).bind(r.bucket_id).bind(line).execute(&mut *db).await?;
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,CASE WHEN $11 THEN $12::text::qty ELSE -($12::text::qty) END,$13,$14)")
            .bind(org).bind(Uuid::now_v7()).bind(posting).bind(doc).bind(line).bind(r.bucket_id).bind(r.warehouse_id).bind(&r.quality)
            .bind(r.sku_id).bind(r.lot_id).bind(r.gain).bind(r.qty).bind(value).bind(time).execute(&mut *db).await?;
        sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality)
            SELECT org_id,business_date,$3,$4,$5,$6 FROM stock_doc WHERE org_id=$1 AND id=$2
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(org).bind(doc).bind(r.warehouse_id).bind(r.sku_id).bind(r.lot_id).bind(r.quality).execute(&mut *db).await?;
    }
    sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(posting)
        .execute(db)
        .await?;
    Ok(posting)
}
