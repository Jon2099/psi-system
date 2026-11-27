use super::digest;
use crate::{
    command::{Command, Error, Result},
    stock::lock_scope,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reserve {
    pub sales_line_id: Uuid,
    pub expected_version: i64,
    pub quantity: String,
}
#[derive(sqlx::FromRow)]
struct Pick {
    bucket_id: Uuid,
    lot_id: Uuid,
    tracking_mode: String,
    internal_no: String,
    expires_on: Option<NaiveDate>,
    quantity: String,
    fulfilled: bool,
}

pub async fn reserve(db: &PgPool, cmd: Command<'_>, id: Uuid, input: Reserve) -> Result<Value> {
    let line = input.sales_line_id;
    if input.expected_version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_role(&mut tx, "salesperson").await?;
    let (state, version): (String, i64) = sqlx::query_as(
        "SELECT status,version FROM sales_order WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let (wh, sku, delivery, promised): (Uuid, Uuid, NaiveDate, i32) = sqlx::query_as(
        "SELECT warehouse_id,sku_id,delivery_on,min_remaining_days FROM sales_order_line
        WHERE org_id=$1 AND order_id=$2 AND id=$3 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(line)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![wh], false)
        .await
        .map_err(Error::hide_denied)?;
    let action = "reservation.allocate";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &digest(&(id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if version != input.expected_version {
        return Err(Error::Version);
    }
    if state != "confirmed" {
        return Err(Error::State);
    }
    let (scale,expiry,minimum,zone):(i16,bool,i32,String)=sqlx::query_as("SELECT s.qty_scale,s.expiry_required,s.min_ship_days,w.timezone
        FROM sku s JOIN warehouse w ON s.org_id=w.org_id WHERE s.org_id=$1 AND s.id=$2 AND w.id=$3 AND w.enabled AND w.kind='saleable' AND s.enabled FOR SHARE OF s,w")
        .bind(cmd.org).bind(sku).bind(wh).fetch_optional(&mut *tx).await?.ok_or(Error::State)?;
    if psi_domain::positive_or_zero(&input.quantity, scale as u32) != Ok(true) {
        return Err(Error::Invalid);
    }
    // Inventory commands lock identities before the warehouse/SKU control row. FEFO is applied only after locking.
    let identities:Vec<Uuid>=sqlx::query_scalar("SELECT lot.id FROM lot WHERE lot.org_id=$1 AND lot.sku_id=$2 AND EXISTS (
        SELECT FROM stock_balance b WHERE b.org_id=lot.org_id AND b.lot_id=lot.id AND b.warehouse_id=$3 AND b.quality='qualified' AND b.on_hand>b.reserved)
        ORDER BY lot.id FOR UPDATE").bind(cmd.org).bind(sku).bind(wh).fetch_all(&mut *tx).await?;
    lock_scope(&mut tx, cmd.org, wh, sku).await?;
    let buckets: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3
        AND lot_id=ANY($4) AND quality='qualified' ORDER BY id FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(wh)
    .bind(sku)
    .bind(&identities)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("SELECT id FROM reservation WHERE org_id=$1 AND sales_line_id=$2 AND state IN ('active','pending_realloc') ORDER BY id FOR UPDATE")
        .bind(cmd.org).bind(line).fetch_all(&mut *tx).await?;
    let (now, threshold, expires): (DateTime<Utc>, NaiveDate, DateTime<Utc>) = sqlx::query_as(
        "SELECT t,greatest((t AT TIME ZONE $1)::date,$2::date),
        ($2::date+8)::timestamp AT TIME ZONE $1 FROM (SELECT clock_timestamp() AS t) n",
    )
    .bind(&zone)
    .bind(delivery)
    .fetch_one(&mut *tx)
    .await?;
    if expires <= now {
        return Err(Error::State);
    }
    let (within,remaining):(bool,String)=sqlx::query_as("SELECT room >= $3::text::qty,(room-$3::text::qty)::qty::text FROM (
        SELECT l.ordered-l.shipped-l.closed-coalesce((SELECT sum(allocated-shipped-released) FROM reservation WHERE org_id=l.org_id AND sales_line_id=l.id
        AND state IN ('active','pending_realloc')),0) AS room FROM sales_order_line l WHERE l.org_id=$1 AND l.id=$2) q")
        .bind(cmd.org).bind(line).bind(&input.quantity).fetch_one(&mut *tx).await?;
    if !within {
        return Err(Error::Insufficient);
    }
    let policy = Allocation {
        org: cmd.org,
        warehouse: wh,
        sku,
        line,
        now,
        expires,
        expiry,
        threshold,
        minimum: minimum.max(promised),
    };
    let allocations = policy
        .apply(&mut tx, &buckets, &input.quantity, member, None)
        .await?;
    sqlx::query("UPDATE sales_order SET version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(cmd.org)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let reply = json!({"id":id,"sales_line_id":line,"version":version+1,"allocated":input.quantity,"remaining_to_allocate":remaining,"allocations":allocations});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

pub(super) struct Allocation {
    pub org: Uuid,
    pub warehouse: Uuid,
    pub sku: Uuid,
    pub line: Uuid,
    pub now: DateTime<Utc>,
    pub expires: DateTime<Utc>,
    pub expiry: bool,
    pub threshold: NaiveDate,
    pub minimum: i32,
}
impl Allocation {
    pub(super) async fn apply(
        &self,
        db: &mut sqlx::PgConnection,
        buckets: &[Uuid],
        qty: &str,
        member: Uuid,
        reason: Option<&str>,
    ) -> Result<Vec<Value>> {
        let picks = sqlx::query_as::<_, Pick>(include_str!("allocate.sql"))
            .bind(self.org)
            .bind(buckets)
            .bind(self.expiry)
            .bind(self.threshold)
            .bind(self.minimum)
            .bind(self.line)
            .bind(qty)
            .bind(self.now)
            .fetch_all(&mut *db)
            .await?;
        if !picks.first().is_some_and(|p| p.fulfilled) {
            return Err(Error::Insufficient);
        }
        let mut allocations = Vec::new();
        for p in picks {
            let (rid,rv,deadline):(Uuid,i64,DateTime<Utc>)=sqlx::query_as("INSERT INTO reservation(org_id,id,sales_line_id,warehouse_id,sku_id,lot_id,bucket_id,allocated,expires_at)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9)
            ON CONFLICT(org_id,sales_line_id,bucket_id) WHERE state IN ('active','pending_realloc') DO UPDATE
            SET allocated=reservation.allocated+excluded.allocated,version=reservation.version+1 RETURNING id,version,expires_at")
            .bind(self.org).bind(Uuid::now_v7()).bind(self.line).bind(self.warehouse).bind(self.sku).bind(p.lot_id).bind(p.bucket_id).bind(&p.quantity).bind(self.expires)
            .fetch_one(&mut *db).await?;
            sqlx::query(
            "UPDATE stock_balance SET reserved=reserved+$3::text::qty WHERE org_id=$1 AND id=$2",
        )
        .bind(self.org)
        .bind(p.bucket_id)
        .bind(&p.quantity)
        .execute(&mut *db)
        .await?;
            sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,actor_ref,occurred_at,reason) VALUES($1,$2,$3,$7,$4::text::qty,$5,$6,$8)")
            .bind(self.org).bind(Uuid::now_v7()).bind(rid).bind(&p.quantity).bind(member.to_string()).bind(self.now).bind(if reason.is_some() {"realloc"} else {"allocate"}).bind(reason).execute(&mut *db).await?;
            let mut item = json!({"reservation_id":rid,"version":rv,"bucket_id":p.bucket_id,"tracking_mode":p.tracking_mode,"quantity":p.quantity,"expires_at":deadline});
            match p.tracking_mode.as_str() {
                "lot" => {
                    item["lot_id"] = json!(p.lot_id);
                    item["internal_no"] = json!(p.internal_no);
                    if let Some(date) = p.expires_on {
                        item["expires_on"] = json!(date);
                    }
                }
                "serial" => {
                    item["serial_id"] = json!(p.lot_id);
                    item["serial_no"] = json!(p.internal_no);
                }
                _ => {}
            }
            allocations.push(item);
        }
        Ok(allocations)
    }
}
