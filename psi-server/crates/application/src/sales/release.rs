use super::{digest, reserve::Allocation};
use crate::{
    command::{Command, Error, Result},
    stock::lock_control,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub expected_version: i64,
    pub expected_order_version: i64,
    pub quantity: String,
    pub reason: String,
}

#[derive(sqlx::FromRow)]
struct Source {
    org_id: Uuid,
    id: Uuid,
    order_id: Uuid,
    sales_line_id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    bucket_id: Uuid,
}
impl Source {
    async fn lock_inventory(
        &self,
        db: &mut PgConnection,
        target: Option<(Uuid, Uuid)>,
    ) -> sqlx::Result<()> {
        sqlx::query("SELECT id FROM sales_order_line WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(self.org_id)
            .bind(self.sales_line_id)
            .fetch_one(&mut *db)
            .await?;
        let mut lots = vec![self.lot_id];
        let mut buckets = vec![self.bucket_id];
        if let Some((bucket, lot)) = target {
            lots.push(lot);
            buckets.push(bucket);
        }
        sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
            .bind(self.org_id)
            .bind(lots)
            .fetch_all(&mut *db)
            .await?;
        lock_control(db, self.org_id, self.warehouse_id, self.sku_id).await?;
        sqlx::query(
            "SELECT id FROM stock_balance WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE",
        )
        .bind(self.org_id)
        .bind(&buckets)
        .fetch_all(&mut *db)
        .await?;
        sqlx::query(
            "SELECT id FROM reservation WHERE org_id=$1 AND sales_line_id=$2 AND bucket_id=ANY($3)
            AND state IN ('active','pending_realloc') ORDER BY id FOR UPDATE",
        )
        .bind(self.org_id)
        .bind(self.sales_line_id)
        .bind(&buckets)
        .fetch_all(db)
        .await?;
        Ok(())
    }
    async fn record(
        &self,
        db: &mut PgConnection,
        qty: &str,
        kind: &str,
        actor: &str,
        reason: &str,
    ) -> sqlx::Result<i64> {
        sqlx::query(include_str!("release_balance.sql"))
            .bind(self.org_id)
            .bind(self.bucket_id)
            .bind(self.id)
            .bind(qty)
            .bind(Uuid::now_v7())
            .bind(kind)
            .bind(actor)
            .bind(reason)
            .execute(&mut *db)
            .await?;
        sqlx::query_scalar(
            "UPDATE sales_order SET version=version+1 WHERE org_id=$1 AND id=$2 RETURNING version",
        )
        .bind(self.org_id)
        .bind(self.order_id)
        .fetch_one(db)
        .await
    }
}
pub async fn release(pool: &PgPool, cmd: Command<'_>, id: Uuid, input: Release) -> Result<Value> {
    change(pool, cmd, id, input, None).await
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reallocate {
    pub target_bucket_id: Uuid,
    #[serde(flatten)]
    pub release: Release,
}
pub async fn reallocate(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: Reallocate,
) -> Result<Value> {
    change(pool, cmd, id, input.release, Some(input.target_bucket_id)).await
}
async fn change(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: Release,
    target_id: Option<Uuid>,
) -> Result<Value> {
    if input.expected_version < 1
        || input.expected_order_version < 1
        || input.reason.trim().is_empty()
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd
        .require_any_role(&mut tx, &["salesperson", "warehouse_supervisor"])
        .await?;
    let src:Source=sqlx::query_as("SELECT r.org_id,r.id,l.order_id,r.sales_line_id,r.warehouse_id,r.sku_id,r.lot_id,r.bucket_id
        FROM reservation r JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id) WHERE r.org_id=$1 AND r.id=$2")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let ov: i64 =
        sqlx::query_scalar("SELECT version FROM sales_order WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(cmd.org)
            .bind(src.order_id)
            .fetch_one(&mut *tx)
            .await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![src.warehouse_id], false)
        .await
        .map_err(Error::hide_denied)?;
    let action = if target_id.is_some() {
        "reservation.reallocate"
    } else {
        "reservation.release"
    };
    if let Some(reply) = cmd
        .claim(
            &mut tx,
            member,
            action,
            src.order_id,
            &digest(&(id, &input, target_id)),
        )
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if ov != input.expected_order_version {
        return Err(Error::Version);
    }
    let scale: i16 =
        sqlx::query_scalar("SELECT qty_scale FROM sku WHERE org_id=$1 AND id=$2 FOR SHARE")
            .bind(cmd.org)
            .bind(src.sku_id)
            .fetch_one(&mut *tx)
            .await?;
    if psi_domain::positive_or_zero(&input.quantity, scale as u32) != Ok(true) {
        return Err(Error::Invalid);
    }
    let target = if let Some(bucket) = target_id {
        if bucket == src.bucket_id {
            return Err(Error::Invalid);
        }
        let lot=sqlx::query_scalar("SELECT lot_id FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND id=$4")
            .bind(cmd.org).bind(src.warehouse_id).bind(src.sku_id).bind(bucket).fetch_optional(&mut *tx).await?.ok_or(Error::Invalid)?;
        Some((bucket, lot))
    } else {
        None
    };
    src.lock_inventory(&mut tx, target).await?;
    if target_id.is_none() {
        match crate::stock::require_unfrozen(&mut tx, cmd.org, src.warehouse_id, src.sku_id).await {
            Err(Error::Frozen) => {
                cmd.require_role(&mut tx, "warehouse_supervisor").await?;
            }
            other => other?,
        }
    }
    let (rv,state,expires,fits):(i64,String,DateTime<Utc>,bool)=sqlx::query_as("SELECT version,state,expires_at,allocated-released-shipped >= $3::text::qty FROM reservation WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org).bind(id).bind(&input.quantity).fetch_one(&mut *tx).await?;
    if rv != input.expected_version {
        return Err(Error::Version);
    }
    if !matches!(state.as_str(), "active" | "pending_realloc") {
        return Err(Error::State);
    }
    if !fits {
        return Err(Error::Insufficient);
    }
    let allocation = if let Some(bucket) = target_id {
        let (now,expiry,threshold,minimum):(DateTime<Utc>,bool,NaiveDate,i32)=sqlx::query_as("SELECT t,s.expiry_required,
            greatest(l.delivery_on,(t AT TIME ZONE w.timezone)::date),greatest(s.min_ship_days,l.min_remaining_days) FROM sales_order_line l
            JOIN sales_order o ON (o.org_id,o.id)=(l.org_id,l.order_id) JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,l.warehouse_id)
            JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id) CROSS JOIN (SELECT clock_timestamp() AS t) n
            WHERE l.org_id=$1 AND l.id=$2 AND o.status='confirmed' AND w.enabled AND w.kind='saleable' AND s.enabled FOR SHARE OF w,s")
            .bind(cmd.org).bind(src.sales_line_id).fetch_optional(&mut *tx).await?.ok_or(Error::State)?;
        if expires <= now {
            return Err(Error::State);
        }
        crate::stock::require_unfrozen(&mut tx, cmd.org, src.warehouse_id, src.sku_id).await?;
        let policy = Allocation {
            org: cmd.org,
            warehouse: src.warehouse_id,
            sku: src.sku_id,
            line: src.sales_line_id,
            now,
            expires,
            expiry,
            threshold,
            minimum,
        };
        Some(
            policy
                .apply(
                    &mut tx,
                    &[bucket],
                    &input.quantity,
                    member,
                    Some(&input.reason),
                )
                .await?
                .remove(0),
        )
    } else {
        None
    };
    let (state, net): (String, String) = sqlx::query_as(
        "UPDATE reservation SET released=released+$3::text::qty,version=version+1,
        state=CASE WHEN allocated=shipped+released+$3::text::qty THEN 'released' ELSE state END,
        released_at=CASE WHEN allocated=shipped+released+$3::text::qty THEN clock_timestamp() END,
        released_by=CASE WHEN allocated=shipped+released+$3::text::qty THEN $4::uuid END,
        released_reason=CASE WHEN allocated=shipped+released+$3::text::qty THEN $5::text END
        WHERE org_id=$1 AND id=$2 RETURNING state,(allocated-shipped-released)::qty::text",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(&input.quantity)
    .bind(member)
    .bind(&input.reason)
    .fetch_one(&mut *tx)
    .await?;
    let order_version = src
        .record(
            &mut tx,
            &input.quantity,
            "release",
            &member.to_string(),
            &input.reason,
        )
        .await?;
    let mut reply = json!({"reservation_id":id,"order_id":src.order_id,"version":rv+1,"order_version":order_version,"remaining":net,"state":state,"released":input.quantity});
    if let Some(target) = allocation {
        reply["target"] = target;
    }
    cmd.finish(&mut tx, member, action, src.order_id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub async fn expire_next(pool: &PgPool) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let src:Option<Source>=sqlx::query_as("SELECT r.org_id,r.id,o.id AS order_id,r.sales_line_id,r.warehouse_id,r.sku_id,r.lot_id,r.bucket_id
        FROM reservation r JOIN sales_order_line l ON (l.org_id,l.id)=(r.org_id,r.sales_line_id)
        JOIN sales_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
        WHERE r.state IN ('active','pending_realloc') AND r.expires_at<=clock_timestamp()
        ORDER BY r.expires_at,r.org_id,r.id LIMIT 1 FOR UPDATE OF o SKIP LOCKED").fetch_optional(&mut *tx).await?;
    let Some(src) = src else {
        tx.commit().await?;
        return Ok(false);
    };
    src.lock_inventory(&mut tx, None).await?;
    let qty:Option<String>=sqlx::query_scalar("SELECT (allocated-shipped-released)::qty::text FROM reservation
        WHERE org_id=$1 AND id=$2 AND state IN ('active','pending_realloc') AND expires_at<=clock_timestamp() FOR UPDATE")
        .bind(src.org_id).bind(src.id).fetch_optional(&mut *tx).await?;
    let Some(qty) = qty else {
        tx.commit().await?;
        return Ok(false);
    };
    sqlx::query("UPDATE reservation SET released=allocated-shipped,state='expired',released_at=clock_timestamp(),released_reason='reservation_expired',version=version+1
        WHERE org_id=$1 AND id=$2").bind(src.org_id).bind(src.id).execute(&mut *tx).await?;
    src.record(&mut tx, &qty, "expire", "psi-worker", "reservation_expired")
        .await?;
    tx.commit().await?;
    Ok(true)
}
