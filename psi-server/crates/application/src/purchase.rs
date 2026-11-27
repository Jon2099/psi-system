use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub partner_id: Uuid,
    pub business_date: NaiveDate,
    pub due_on: NaiveDate,
    pub lines: Vec<Line>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub unit_code: String,
    pub unit_qty: String,
    pub ordered: String,
    pub net_price_per_base: String,
}

impl Line {
    pub(crate) async fn price(
        &self,
        db: &mut sqlx::PgConnection,
        org: Uuid,
    ) -> Result<(String, Option<String>, i64)> {
        let (description,scale,ratio,mode):(String,i16,Option<String>,String)=sqlx::query_as("SELECT s.name || ' ' || s.specification,s.qty_scale,u.base_per_unit::text,s.tracking_mode
            FROM sku s JOIN sku_unit u ON (u.org_id,u.sku_id)=(s.org_id,s.id) WHERE s.org_id=$1 AND s.id=$2 AND u.unit_code=$3 AND s.enabled FOR SHARE OF s,u")
            .bind(org).bind(self.sku_id).bind(&self.unit_code).fetch_optional(db).await?.ok_or(Error::Invalid)?;
        if mode == "serial" && ratio.is_none() {
            return Err(Error::Invalid);
        }
        let amounts = psi_domain::order_amounts(
            &self.unit_qty,
            &self.ordered,
            &self.net_price_per_base,
            ratio.as_deref(),
            scale as u32,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((description, ratio, amounts.net_minor))
    }
}

use crate::command::Result;
pub use crate::command::{Command, Error};

pub async fn create(pool: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    if input.lines.is_empty() {
        return Err(Error::Invalid);
    }
    let hash = Sha256::digest(serde_json::to_vec(&input).expect("purchase order serialization"));
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "purchaser").await?;
    let mut warehouses = input.lines.iter().map(|r| r.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    let action = "purchase.create";
    if let Some(reply) = cmd.claim(&mut tx, member, action, id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let partner: String = sqlx::query_scalar(
        "SELECT name FROM partner WHERE org_id=$1 AND id=$2 AND enabled AND is_supplier FOR SHARE",
    )
    .bind(cmd.org)
    .bind(input.partner_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Invalid)?;
    let doc_no = format!("PO-{id}");
    sqlx::query("INSERT INTO purchase_order(org_id,id,doc_no,partner_id,partner_name,business_date,due_on,status,created_by)
        VALUES($1,$2,$3,$4,$5,$6,$7,'draft',$8)").bind(cmd.org).bind(id).bind(&doc_no).bind(input.partner_id)
        .bind(partner).bind(input.business_date).bind(input.due_on).bind(member).execute(&mut *tx).await?;
    for (index, line) in input.lines.iter().enumerate() {
        let (description, ratio, net_minor) = line.price(&mut tx, cmd.org).await?;
        let line_no = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        sqlx::query("INSERT INTO purchase_order_line(org_id,id,order_id,line_no,warehouse_id,sku_id,sku_description,unit_code,unit_qty,base_per_unit,ordered,net_price_per_base,net_minor)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::text::qty,$10::text::qty,$11::text::qty,$12::text::unit_price,$13)")
            .bind(cmd.org).bind(Uuid::now_v7()).bind(id).bind(line_no).bind(line.warehouse_id).bind(line.sku_id)
            .bind(description).bind(&line.unit_code).bind(&line.unit_qty).bind(ratio).bind(&line.ordered).bind(&line.net_price_per_base)
            .bind(net_minor).execute(&mut *tx).await?;
    }
    let body = json!({"id":id,"doc_no":doc_no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, action, id, 201, &body).await?;
    tx.commit().await?;
    Ok(body)
}

pub async fn confirm(pool: &PgPool, cmd: Command<'_>, id: Uuid, version: i64) -> Result<Value> {
    if version <= 0 {
        return Err(Error::Invalid);
    }
    let hash = Sha256::digest(format!("{id}:{version}").as_bytes());
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "purchaser").await?;
    let (doc_no, status, current): (String, String, i64) = sqlx::query_as(
        "SELECT doc_no,status,version FROM purchase_order WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let mut warehouses: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT warehouse_id FROM purchase_order_line WHERE org_id=$1 AND order_id=$2",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if warehouses.is_empty() {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let action = "purchase.confirm";
    if let Some(reply) = cmd.claim(&mut tx, member, action, id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    if current != version {
        return Err(Error::Version);
    }
    if status != "draft" {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    // Confirm the draft against the current catalog in the same transaction.
    let supplier:Option<String>=sqlx::query_scalar("SELECT p.name FROM partner p JOIN purchase_order o ON (o.org_id,o.partner_id)=(p.org_id,p.id)
        WHERE o.org_id=$1 AND o.id=$2 AND p.enabled AND p.is_supplier FOR SHARE OF p")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?;
    let supplier = supplier.ok_or(Error::State)?;
    let rows = sqlx::query_as::<_, ConfirmLine>(include_str!("confirm_lines.sql"))
        .bind(cmd.org)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    for line in rows {
        if !line.enabled || !line.valid_conversion {
            return Err(Error::State);
        }
        sqlx::query("UPDATE purchase_order_line SET sku_description=$3,base_per_unit=$4::text::qty WHERE org_id=$1 AND id=$2")
            .bind(cmd.org).bind(line.id).bind(line.description).bind(line.ratio).execute(&mut *tx).await?;
    }
    let version:i64=sqlx::query_scalar("UPDATE purchase_order SET status='confirmed',version=version+1,partner_name=$3 WHERE org_id=$1 AND id=$2 RETURNING version")
        .bind(cmd.org).bind(id).bind(supplier).fetch_one(&mut *tx).await?;
    let body = json!({"id":id,"doc_no":doc_no,"status":"confirmed","version":version});
    cmd.finish(&mut tx, member, action, id, 200, &body).await?;
    tx.commit().await?;
    Ok(body)
}

#[derive(sqlx::FromRow)]
pub(crate) struct ConfirmLine {
    pub(crate) id: Uuid,
    pub(crate) enabled: bool,
    pub(crate) description: String,
    pub(crate) ratio: Option<String>,
    pub(crate) valid_conversion: bool,
}
