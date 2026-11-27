mod release;
pub use release::{Reallocate, Release, expire_next, reallocate, release};
mod reserve;
use crate::{
    command::{Command, Error, Result},
    purchase,
};
use chrono::NaiveDate;
pub use reserve::{Reserve, reserve};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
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
    pub delivery_on: Option<NaiveDate>,
    pub min_remaining_days: Option<i32>,
    #[serde(flatten)]
    pub order: purchase::Line,
}
fn digest(input: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(input).expect("serializable sales command")).to_vec()
}
async fn customer(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<(String, i32)> {
    sqlx::query_as("SELECT name,min_delivery_days FROM partner WHERE org_id=$1 AND id=$2 AND enabled AND is_customer FOR SHARE")
        .bind(org).bind(id).fetch_optional(db).await?.ok_or(Error::Invalid)
}

pub async fn create(db: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    if input.lines.is_empty() {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_role(&mut tx, "salesperson").await?;
    let mut warehouses = input.lines.iter().map(|l| l.order.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    let action = "sales.create";
    if let Some(v) = cmd
        .claim(&mut tx, member, action, id, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(v);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let (partner, minimum) = customer(&mut tx, cmd.org, input.partner_id).await?;
    let doc_no = format!("SO-{id}");
    sqlx::query("INSERT INTO sales_order(org_id,id,doc_no,partner_id,partner_name,business_date,due_on,status,created_by)
        VALUES($1,$2,$3,$4,$5,$6,$7,'draft',$8)").bind(cmd.org).bind(id).bind(&doc_no).bind(input.partner_id).bind(partner)
        .bind(input.business_date).bind(input.due_on).bind(member).execute(&mut *tx).await?;
    for (index, l) in input.lines.iter().enumerate() {
        let days = l.min_remaining_days.unwrap_or(minimum);
        if days < minimum {
            return Err(Error::Invalid);
        }
        let line = &l.order;
        let (description, ratio, net) = line.price(&mut tx, cmd.org).await?;
        sqlx::query("INSERT INTO sales_order_line(org_id,id,order_id,line_no,warehouse_id,sku_id,sku_description,unit_code,unit_qty,base_per_unit,ordered,
            net_price_per_base,net_minor,delivery_on,min_remaining_days) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::text::qty,$10::text::qty,$11::text::qty,$12::text::unit_price,$13,$14,$15)")
            .bind(cmd.org).bind(Uuid::now_v7()).bind(id).bind(i32::try_from(index+1).map_err(|_|Error::Invalid)?).bind(line.warehouse_id).bind(line.sku_id)
            .bind(description).bind(&line.unit_code).bind(&line.unit_qty).bind(ratio).bind(&line.ordered).bind(&line.net_price_per_base).bind(net)
            .bind(l.delivery_on.unwrap_or(input.due_on)).bind(days).execute(&mut *tx).await?;
    }
    let reply = json!({"id":id,"doc_no":doc_no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, action, id, 201, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

pub async fn confirm(db: &PgPool, cmd: Command<'_>, id: Uuid, version: i64) -> Result<Value> {
    if version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_role(&mut tx, "salesperson").await?;
    let (doc_no,partner_id,status,current):(String,Uuid,String,i64)=sqlx::query_as("SELECT doc_no,partner_id,status,version FROM sales_order WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let mut warehouses = sqlx::query_scalar(
        "SELECT DISTINCT warehouse_id FROM sales_order_line WHERE org_id=$1 AND order_id=$2",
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
    let action = "sales.confirm";
    if let Some(v) = cmd
        .claim(&mut tx, member, action, id, &digest(&(id, version)))
        .await?
    {
        tx.commit().await?;
        return Ok(v);
    }
    if current != version {
        return Err(Error::Version);
    }
    if status != "draft" {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let (name, minimum) = customer(&mut tx, cmd.org, partner_id).await.map_err(|e| {
        if matches!(e, Error::Invalid) {
            Error::State
        } else {
            e
        }
    })?;
    let lines = sqlx::query_as::<_, purchase::ConfirmLine>(include_str!("confirm.sql"))
        .bind(cmd.org)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    for line in lines {
        if !line.enabled || !line.valid_conversion {
            return Err(Error::State);
        }
        sqlx::query("UPDATE sales_order_line SET sku_description=$3,base_per_unit=$4::text::qty,min_remaining_days=greatest(min_remaining_days,$5) WHERE org_id=$1 AND id=$2")
            .bind(cmd.org).bind(line.id).bind(line.description).bind(line.ratio).bind(minimum).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE sales_order SET status='confirmed',confirmed_at=now(),version=version+1,partner_name=$3 WHERE org_id=$1 AND id=$2")
        .bind(cmd.org).bind(id).bind(name).execute(&mut *tx).await?;
    let reply = json!({"id":id,"doc_no":doc_no,"status":"confirmed","version":version+1});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
