use super::{Kind, Measure, Portion, Source, digest, sources, terms};
use crate::{
    command::{Command, Error, Result},
    trade::Trade,
};
use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Head {
    status: String,
    version: i64,
    doc_no: String,
    business_date: NaiveDate,
    partner_id: Uuid,
}
#[derive(sqlx::FromRow)]
struct Draft {
    id: Uuid,
    original_line_id: Uuid,
    warehouse_id: Uuid,
    bucket_id: Option<Uuid>,
    base_qty: String,
    unit_qty: String,
    unit_code: String,
    target_quality: Option<String>,
}

struct StockLeg {
    bucket: Uuid,
    quality: String,
    cost: i64,
}
async fn receive(
    db: &mut PgConnection,
    org: Uuid,
    l: &Draft,
    s: &Source,
    p: &Portion,
) -> Result<StockLeg> {
    if s.tracking_mode == "serial" {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND lot_id=$2 AND on_hand>0)",
        )
        .bind(org)
        .bind(s.lot_id)
        .fetch_one(&mut *db)
        .await?;
        if present {
            return Err(Error::SerialConflict);
        }
    }
    let (quality,reason):(String,String)=sqlx::query_as("SELECT CASE WHEN reason='sales_return' THEN 'pending' ELSE 'quarantined' END,reason FROM (
        SELECT CASE WHEN lot.recall_status='blocked' THEN 'lot_recalled' WHEN w.kind='quarantine' THEN 'quarantine_warehouse'
                    WHEN $4::text='quarantined' THEN 'abnormal_return' ELSE 'sales_return' END AS reason
        FROM lot,warehouse w WHERE lot.org_id=$1 AND lot.id=$2 AND w.org_id=$1 AND w.id=$3) q")
        .bind(org).bind(s.lot_id).bind(s.warehouse_id).bind(&l.target_quality).fetch_one(&mut *db).await?;
    let bucket:Uuid=sqlx::query_scalar("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9) ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality)
        DO UPDATE SET on_hand=stock_balance.on_hand+excluded.on_hand,value=stock_balance.value+excluded.value RETURNING id")
        .bind(org).bind(Uuid::now_v7()).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(&s.tracking_mode).bind(&quality).bind(&p.qty).bind(p.cost).fetch_one(&mut *db).await?;
    sqlx::query(
        "UPDATE stock_doc_line SET target_quality=$3,quality_reason=$4 WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(l.id)
    .bind(&quality)
    .bind(reason)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE return_source SET bucket_id=$3 WHERE org_id=$1 AND doc_line_id=$2")
        .bind(org)
        .bind(l.id)
        .bind(bucket)
        .execute(db)
        .await?;
    Ok(StockLeg {
        bucket,
        quality,
        cost: p.cost,
    })
}
async fn issue(
    db: &mut PgConnection,
    org: Uuid,
    posting: Uuid,
    l: &Draft,
    p: &Portion,
) -> Result<StockLeg> {
    let bucket = l.bucket_id.ok_or(Error::Invalid)?;
    let quality: String = sqlx::query_scalar(
        "SELECT quality FROM stock_balance WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(org)
    .bind(bucket)
    .fetch_one(&mut *db)
    .await?;
    if quality == "pending" {
        let fits: bool = sqlx::query_scalar("SELECT remaining_pending_qty($1,$2)>=$3::text::qty")
            .bind(org)
            .bind(l.original_line_id)
            .bind(&p.qty)
            .fetch_one(&mut *db)
            .await?;
        if !fits {
            return Err(Error::ReturnExceeded);
        }
    }
    let cost = sqlx::query_scalar(include_str!("../issue_cost.sql"))
        .bind(org)
        .bind(bucket)
        .bind(posting)
        .bind(&p.qty)
        .bind(false)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Insufficient)?;
    Ok(StockLeg {
        bucket,
        quality,
        cost,
    })
}

pub async fn post(
    pool: &PgPool,
    cmd: Command<'_>,
    kind: Kind,
    doc: Uuid,
    version: i64,
) -> Result<Value> {
    if version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let locked = LockedDoc::load(&mut tx, org, doc, kind).await?;
    let head = &locked.head;
    let mut warehouses = locked.rows.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let action = format!("{}.post", kind.name());
    if let Some(reply) = cmd
        .claim(
            &mut tx,
            member,
            &action,
            doc,
            &digest(&(kind, doc, version)),
        )
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if head.version != version {
        return Err(Error::Version);
    }
    if head.status != "draft" {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let reply = locked.apply(&mut tx, &cmd, member, None).await?;
    cmd.finish(&mut tx, member, &action, doc, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub(crate) struct LockedDoc {
    doc: Uuid,
    kind: Kind,
    head: Head,
    rows: Vec<Draft>,
}
impl LockedDoc {
    pub(crate) async fn load(
        db: &mut PgConnection,
        org: Uuid,
        doc: Uuid,
        kind: Kind,
    ) -> Result<Self> {
        let head:Head=sqlx::query_as("SELECT status,version,doc_no,business_date,partner_id FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind=$3 FOR UPDATE")
        .bind(org).bind(doc).bind(kind.name()).fetch_optional(&mut *db).await?.ok_or(Error::Hidden)?;
        let rows:Vec<Draft>=sqlx::query_as("SELECT l.id,r.original_line_id,l.warehouse_id,r.bucket_id,l.base_qty::text,l.unit_qty::text,l.unit_code,l.target_quality
        FROM stock_doc_line l JOIN return_source r ON (r.org_id,r.doc_line_id)=(l.org_id,l.id) WHERE l.org_id=$1 AND l.doc_id=$2 ORDER BY l.line_no FOR UPDATE OF l,r")
        .bind(org).bind(doc).fetch_all(&mut *db).await?;
        Ok(Self {
            doc,
            kind,
            head,
            rows,
        })
    }
    pub(crate) async fn apply(
        &self,
        db: &mut PgConnection,
        cmd: &Command<'_>,
        member: Uuid,
        replaced: Option<crate::trade::RejectedSource>,
    ) -> Result<Value> {
        let org = cmd.org;
        let Self { head, rows, .. } = self;
        let (doc, kind) = (self.doc, self.kind);
        let ids = rows.iter().map(|r| r.original_line_id).collect::<Vec<_>>();
        let map = sources(db, org, kind, &ids).await?;
        let (partner, due) = terms(&map)?;
        if partner != head.partner_id {
            return Err(Error::State);
        }
        let lots = map.values().map(|s| s.lot_id).collect::<Vec<_>>();
        sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
            .bind(org)
            .bind(lots)
            .fetch_all(&mut *db)
            .await?;
        for (wh, sku) in map
            .values()
            .map(|s| (s.warehouse_id, s.sku_id))
            .collect::<BTreeSet<_>>()
        {
            crate::stock::lock_scope(db, org, wh, sku).await?;
        }
        let time = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *db)
            .await?;
        let trade = Trade::new(doc, kind.name(), partner, due, time).replacing(replaced);
        trade.start(db, org, member).await?;
        let mut lines = Vec::new();
        for l in rows {
            let s = &map[&l.original_line_id];
            let m = Measure {
                code: &l.unit_code,
                units: &l.unit_qty,
                base: Some(&l.base_qty),
                ratio: s.ratio.as_deref(),
                packed: l.unit_code == s.unit_code
                    && l.unit_code != s.base_unit
                    && s.ratio.is_some(),
            };
            let p = s.portion(db, org, None, &m).await?;
            let leg = match kind {
                Kind::Sales => receive(db, org, l, s, &p).await?,
                Kind::Purchase => issue(db, org, trade.id, l, &p).await?,
            };
            sqlx::query(
                "UPDATE stock_doc_line SET base_qty=$3::text::qty WHERE org_id=$1 AND id=$2",
            )
            .bind(org)
            .bind(l.id)
            .bind(&p.qty)
            .execute(&mut *db)
            .await?;
            sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
            VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,$11::text::qty*$14::integer,$12::bigint*$14::integer,$13)")
            .bind(org).bind(Uuid::now_v7()).bind(trade.id).bind(doc).bind(l.id).bind(leg.bucket).bind(s.warehouse_id).bind(&leg.quality)
            .bind(s.sku_id).bind(s.lot_id).bind(&p.qty).bind(leg.cost).bind(time).bind(if kind==Kind::Sales{1}else{-1}).execute(&mut *db).await?;
            sqlx::query("INSERT INTO trade_line(org_id,doc_line_id,posting_id,doc_id,original_line_id,sales_line_id,purchase_line_id,base_qty,net_price_per_base,amount_minor,cost_minor)
            SELECT $1,$2,$3,$4,doc_line_id,sales_line_id,purchase_line_id,$6::text::qty,net_price_per_base,$7,$8 FROM trade_line WHERE org_id=$1 AND doc_line_id=$5")
            .bind(org).bind(l.id).bind(trade.id).bind(doc).bind(s.id).bind(p.qty).bind(p.amount).bind(leg.cost).execute(&mut *db).await?;
            sqlx::query("INSERT INTO report_dirty(org_id,business_date,warehouse_id,sku_id,lot_id,quality) VALUES($1,$2,$3,$4,$5,$6)
            ON CONFLICT(org_id,warehouse_id,sku_id,lot_id,quality,business_date) DO UPDATE SET version=report_dirty.version+1,marked_at=excluded.marked_at")
            .bind(org).bind(head.business_date).bind(s.warehouse_id).bind(s.sku_id).bind(s.lot_id).bind(&leg.quality).execute(&mut *db).await?;
            lines.push(json!({"line_id":l.id,"order_line_id":s.sales_line_id.or(s.purchase_line_id),"original_line_id":s.id,"amount_minor":p.amount.to_string(),"cost_minor":leg.cost.to_string()}));
        }
        let update_orders = match kind {
            Kind::Sales => {
                "UPDATE sales_order SET version=version+1 WHERE org_id=$1 AND id IN (SELECT order_id FROM sales_order_line WHERE org_id=$1 AND id=ANY($2))"
            }
            Kind::Purchase => {
                "UPDATE purchase_order SET version=version+1 WHERE org_id=$1 AND id IN (SELECT order_id FROM purchase_order_line WHERE org_id=$1 AND id=ANY($2))"
            }
        };
        let order_lines = map
            .values()
            .filter_map(|s| s.sales_line_id.or(s.purchase_line_id))
            .collect::<Vec<_>>();
        sqlx::query(update_orders)
            .bind(org)
            .bind(order_lines)
            .execute(&mut *db)
            .await?;
        trade.seal(db, cmd, lines).await?;
        let reply = json!({"id":doc,"doc_no":head.doc_no,"status":"posted","posting_id":trade.id,"finance_status":"pending","version":head.version+1});
        Ok(reply)
    }
}
