use super::{lock_sources, terms};
use crate::command::{Command, Error, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Head {
    doc_no: String,
    status: String,
    version: i64,
    business_date: NaiveDate,
    occurred_at: Option<DateTime<Utc>>,
    partner_id: Uuid,
}
#[derive(sqlx::FromRow)]
struct Line {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    tracking_mode: String,
    base_qty: String,
    purchase_line_id: Uuid,
}

async fn lock_stock(db: &mut PgConnection, org: Uuid, lines: &[Line]) -> Result<()> {
    let lots: BTreeSet<_> = lines.iter().map(|l| l.lot_id).collect();
    let ids: Vec<_> = lots.into_iter().collect();
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(&ids)
        .fetch_all(&mut *db)
        .await?;
    let scopes: BTreeSet<_> = lines.iter().map(|l| (l.warehouse_id, l.sku_id)).collect();
    for (warehouse, sku) in scopes {
        crate::stock::lock_scope(db, org, warehouse, sku).await?;
    }
    Ok(())
}

struct Posting<'a> {
    org: Uuid,
    doc: Uuid,
    id: Uuid,
    head: &'a Head,
    time: DateTime<Utc>,
}

impl Posting<'_> {
    async fn apply(&self, db: &mut PgConnection, line: &Line) -> Result<Value> {
        let org = self.org;
        if line.tracking_mode == "serial" {
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND lot_id=$2 AND on_hand>0)
                OR EXISTS(SELECT FROM receipt_source r JOIN stock_doc_line l ON (l.org_id,l.id)=(r.org_id,r.doc_line_id)
                    JOIN posting p ON (p.org_id,p.doc_id)=(l.org_id,l.doc_id)
                    WHERE r.org_id=$1 AND r.lot_id=$2 AND p.id<>$3 AND NOT EXISTS(SELECT FROM reversal_source rev
                        WHERE rev.org_id=r.org_id AND rev.original_line_id=r.doc_line_id AND rev.effective_posting_id IS NOT NULL))")
                .bind(org).bind(line.lot_id).bind(self.id).fetch_one(&mut *db).await?;
            if used {
                return Err(Error::SerialConflict);
            }
        }
        // Drafts may share a new identity. Set FIFO time from the first actual receipt under the lot lock.
        sqlx::query(
            "UPDATE lot SET first_received_at=$3 WHERE org_id=$1 AND id=$2
            AND NOT EXISTS(SELECT FROM stock_balance b WHERE b.org_id=$1 AND b.lot_id=$2)",
        )
        .bind(org)
        .bind(line.lot_id)
        .bind(self.head.occurred_at.unwrap_or(self.time))
        .execute(&mut *db)
        .await?;
        let (quality, reason, lock_date): (String, String, bool) =
            sqlx::query_as(include_str!("quality.sql"))
                .bind(org)
                .bind(line.sku_id)
                .bind(line.lot_id)
                .bind(line.warehouse_id)
                .bind(self.time)
                .bind(self.head.occurred_at)
                .fetch_one(&mut *db)
                .await?;
        if lock_date {
            sqlx::query("UPDATE lot SET date_locked_at=$3,version=version+1 WHERE org_id=$1 AND id=$2 AND date_locked_at IS NULL")
                .bind(org).bind(line.lot_id).bind(self.time).execute(&mut *db).await?;
        }
        let amount: i64 = sqlx::query_scalar(include_str!("receive_quantity.sql"))
            .bind(org)
            .bind(line.purchase_line_id)
            .bind(&line.base_qty)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::State)?;
        let bucket:Uuid=sqlx::query_scalar("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality) DO UPDATE
            SET on_hand=stock_balance.on_hand+EXCLUDED.on_hand,value=stock_balance.value+EXCLUDED.value RETURNING id")
            .bind(org).bind(Uuid::now_v7()).bind(line.warehouse_id).bind(line.sku_id).bind(line.lot_id)
            .bind(&line.tracking_mode).bind(&quality).bind(&line.base_qty).bind(amount).fetch_one(&mut *db).await?;
        sqlx::query("UPDATE stock_doc_line SET target_quality=$3,quality_reason=$4 WHERE org_id=$1 AND id=$2")
            .bind(org).bind(line.id).bind(&quality).bind(reason).execute(&mut *db).await?;
        sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,$11::text::qty,$12,$13)")
            .bind(org).bind(Uuid::now_v7()).bind(self.id).bind(self.doc).bind(line.id).bind(bucket).bind(line.warehouse_id)
            .bind(&quality).bind(line.sku_id).bind(line.lot_id).bind(&line.base_qty).bind(amount).bind(self.time).execute(&mut *db).await?;
        sqlx::query("INSERT INTO trade_line(org_id,doc_line_id,posting_id,doc_id,purchase_line_id,base_qty,net_price_per_base,amount_minor,cost_minor)
            SELECT $1,$2,$3,$4,id,$6::text::qty,net_price_per_base,$7,$7 FROM purchase_order_line WHERE org_id=$1 AND id=$5")
            .bind(org).bind(line.id).bind(self.id).bind(self.doc).bind(line.purchase_line_id).bind(&line.base_qty).bind(amount).execute(&mut *db).await?;
        sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality) VALUES($1,$2,$3,$4,$5,$6)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(org).bind(self.head.business_date).bind(line.warehouse_id).bind(line.sku_id).bind(line.lot_id).bind(&quality).execute(db).await?;
        Ok(
            json!({"line_id":line.id,"order_line_id":line.purchase_line_id,"amount_minor":amount.to_string(),"cost_minor":amount.to_string()}),
        )
    }
}

pub async fn post(pool: &PgPool, cmd: Command<'_>, doc: Uuid, version: i64) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let reply = post_in(&mut tx, &cmd, doc, version, None).await?;
    tx.commit().await?;
    Ok(reply)
}
pub(crate) async fn post_in(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    doc: Uuid,
    version: i64,
    replaced: Option<crate::trade::RejectedSource>,
) -> Result<Value> {
    if version <= 0 {
        return Err(Error::Invalid);
    }
    let hash = Sha256::digest(format!("{doc}:{version}").as_bytes());
    let member = cmd.require_role(db, "warehouse_operator").await?;
    let head:Head=sqlx::query_as("SELECT doc_no,status,version,business_date,occurred_at,partner_id FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='receipt' FOR UPDATE")
        .bind(cmd.org).bind(doc).fetch_optional(&mut *db).await?.ok_or(Error::Hidden)?;
    let lines:Vec<Line>=sqlx::query_as("SELECT l.id,l.warehouse_id,l.sku_id,l.lot_id,l.tracking_mode,l.base_qty::text,rs.purchase_line_id
        FROM stock_doc_line l JOIN receipt_source rs ON (rs.org_id,rs.doc_line_id)=(l.org_id,l.id)
        WHERE l.org_id=$1 AND l.doc_id=$2 ORDER BY l.line_no FOR UPDATE OF l,rs")
        .bind(cmd.org).bind(doc).fetch_all(&mut *db).await?;
    let mut warehouses = lines.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(db, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    if replaced.is_none()
        && let Some(reply) = cmd.claim(db, member, "receipt.post", doc, &hash).await?
    {
        return Ok(reply);
    }
    if head.version != version {
        return Err(Error::Version);
    }
    if head.status != "draft" {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(db, member, &mut warehouses, true)
        .await?;
    let ids: Vec<_> = lines.iter().map(|l| l.purchase_line_id).collect();
    let sources = lock_sources(db, cmd.org, &ids).await?;
    let (partner, due) = terms(&sources)?;
    if partner != head.partner_id {
        return Err(Error::State);
    }
    lock_stock(db, cmd.org, &lines).await?;
    let time: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *db)
        .await?;
    let trade = crate::trade::Trade::new(doc, "receipt", partner, due, time).replacing(replaced);
    let posting = Posting {
        org: cmd.org,
        doc,
        id: trade.id,
        head: &head,
        time,
    };
    trade.start(db, cmd.org, member).await?;
    let mut trade_lines = Vec::with_capacity(lines.len());
    for line in &lines {
        trade_lines.push(posting.apply(db, line).await?);
    }
    sqlx::query("UPDATE purchase_order SET version=version+1 WHERE org_id=$1 AND id IN (SELECT order_id FROM purchase_order_line WHERE org_id=$1 AND id=ANY($2))")
        .bind(cmd.org).bind(&ids).execute(&mut *db).await?;
    trade.seal(db, cmd, trade_lines).await?;
    let reply = json!({"id":doc,"doc_no":head.doc_no,"posting_id":posting.id,"status":"posted","finance_status":"pending","version":version+1});
    if replaced.is_none() {
        cmd.finish(db, member, "receipt.post", doc, 200, &reply)
            .await?;
    }
    Ok(reply)
}
