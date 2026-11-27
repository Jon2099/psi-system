mod post;
mod transition;
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
pub use transition::{Action, Decision, transition};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub business_date: NaiveDate,
    pub lines: Vec<Line>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub loss_bucket_id: Option<Uuid>,
    pub lot_id: Option<Uuid>,
    pub serial_no: Option<String>,
    pub base_qty: String,
    pub unit_code: Option<String>,
    pub unit_qty: Option<String>,
    pub loss_reason_code: Option<String>,
    pub reason: Option<String>,
    pub evidence_ref: Option<String>,
    pub responsible_member_id: Option<Uuid>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub expected_version: i64,
    #[serde(flatten)]
    pub draft: Draft,
}
#[derive(sqlx::FromRow)]
struct Head {
    status: String,
    version: i64,
    created_by: Uuid,
    last_edited_by: Option<Uuid>,
    business_date: NaiveDate,
}
async fn head(db: &mut PgConnection, org: Uuid, doc: Uuid) -> Result<Head> {
    sqlx::query_as("SELECT status,version,created_by,last_edited_by,business_date FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='loss' FOR UPDATE")
        .bind(org).bind(doc).fetch_optional(db).await?.ok_or(Error::Hidden)
}
async fn warehouses(db: &mut PgConnection, org: Uuid, doc: Uuid) -> Result<Vec<Uuid>> {
    let found=sqlx::query_scalar("SELECT DISTINCT warehouse_id FROM loss_line_scope WHERE org_id=$1 AND doc_id=$2 ORDER BY warehouse_id").bind(org).bind(doc).fetch_all(db).await?;
    if found.is_empty() {
        return Err(Error::Hidden);
    }
    Ok(found)
}
fn digest(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable loss command")).to_vec()
}
#[derive(sqlx::FromRow)]
struct Item {
    mode: String,
    base_unit: String,
    scale: i16,
    description: String,
    unit_code: String,
    ratio: Option<String>,
}
async fn save_lines(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    doc: Uuid,
    lines: &[Line],
) -> Result<()> {
    if lines.is_empty() {
        return Err(Error::Invalid);
    }
    for (i, l) in lines.iter().enumerate() {
        let selected_bucket: Option<(Uuid, Uuid, Uuid)> = if let Some(bucket) = l.loss_bucket_id {
            Some(sqlx::query_as("SELECT b.warehouse_id,b.sku_id,b.lot_id FROM stock_balance b JOIN warehouse_grant g
                ON (g.org_id,g.warehouse_id)=(b.org_id,b.warehouse_id) AND g.member_id=$3 WHERE b.org_id=$1 AND b.id=$2").bind(org).bind(bucket).bind(member)
                .fetch_optional(&mut *db).await?.ok_or(Error::Hidden)?)
        } else {
            None
        };
        let item:Item=sqlx::query_as("SELECT s.tracking_mode AS mode,s.base_unit,s.qty_scale AS scale,concat_ws(' ',s.name,s.specification) AS description,
            u.unit_code,u.base_per_unit::text AS ratio FROM sku s JOIN sku_unit u ON u.org_id=s.org_id AND u.sku_id=s.id AND u.unit_code=coalesce($3,s.base_unit)
            WHERE s.org_id=$1 AND s.id=$2 FOR SHARE OF s,u").bind(org).bind(l.sku_id).bind(&l.unit_code).fetch_optional(&mut *db).await?.ok_or(Error::Invalid)?;
        let units = l
            .unit_qty
            .as_deref()
            .or_else(|| (item.unit_code == item.base_unit).then_some(l.base_qty.as_str()))
            .ok_or(Error::Invalid)?;
        if item.unit_code == item.base_unit
            && psi_domain::positive_or_zero(units, item.scale as u32) != Ok(true)
        {
            return Err(Error::Invalid);
        }
        psi_domain::order_amounts(
            units,
            &l.base_qty,
            "0",
            item.ratio.as_deref(),
            item.scale as u32,
        )
        .map_err(|_| Error::Invalid)?;
        if l.loss_reason_code.as_ref().is_some_and(|r| {
            !matches!(
                r.as_str(),
                "damaged" | "expired" | "count_shortage" | "other"
            )
        }) {
            return Err(Error::Invalid);
        }
        let lot:Uuid=match item.mode.as_str(){
            "quantity" if l.lot_id.is_none() && l.serial_no.is_none() =>
                sqlx::query_scalar("SELECT id FROM lot WHERE org_id=$1 AND sku_id=$2 AND tracking_mode='quantity'").bind(org).bind(l.sku_id).fetch_optional(&mut *db).await?,
            "lot" if l.serial_no.is_none() && l.lot_id.is_some()=>l.lot_id,
            "serial" if l.lot_id.is_none() && l.serial_no.is_some() && l.base_qty.trim_start_matches('0')=="1" =>
                sqlx::query_scalar("SELECT id FROM lot WHERE org_id=$1 AND sku_id=$2 AND tracking_mode='serial' AND internal_no=$3")
                    .bind(org).bind(l.sku_id).bind(&l.serial_no).fetch_optional(&mut *db).await?,
            _=>return Err(Error::Invalid)
        }.ok_or(Error::Invalid)?;
        if let Some(identity) = selected_bucket {
            if identity != (l.warehouse_id, l.sku_id, lot) {
                return Err(Error::Invalid);
            }
        } else {
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2 AND sku_id=$3 AND lot_id=$4)")
                .bind(org).bind(l.warehouse_id).bind(l.sku_id).bind(lot).fetch_one(&mut *db).await?;
            if !exists {
                return Err(Error::Invalid);
            }
        }
        if let Some(actor) = l.responsible_member_id {
            let found = sqlx::query(
                "SELECT id FROM member WHERE org_id=$1 AND id=$2 AND enabled FOR SHARE",
            )
            .bind(org)
            .bind(actor)
            .fetch_optional(&mut *db)
            .await?;
            if found.is_none() {
                return Err(Error::Invalid);
            }
        }
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,tracking_mode,sku_description,unit_code,unit_qty,base_per_unit,base_qty,
            loss_bucket_id,loss_reason_code,reason,evidence_ref,responsible_member_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::text::qty,$12::text::qty,$13::text::qty,$14,$15,$16,$17,$18)")
            .bind(org).bind(Uuid::now_v7()).bind(doc).bind(i32::try_from(i+1).map_err(|_|Error::Invalid)?).bind(l.warehouse_id).bind(l.sku_id)
            .bind(lot).bind(item.mode).bind(item.description).bind(item.unit_code).bind(units).bind(item.ratio).bind(&l.base_qty).bind(l.loss_bucket_id)
            .bind(&l.loss_reason_code).bind(&l.reason).bind(&l.evidence_ref).bind(l.responsible_member_id).execute(&mut *db).await?;
    }
    Ok(())
}
pub async fn create(pool: &PgPool, cmd: Command<'_>, input: Draft) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut wh = input.lines.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut wh, false)
        .await
        .map_err(Error::hide_denied)?;
    let doc = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "loss.create", doc, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut wh, true)
        .await?;
    let no = format!("LS-{doc}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,$3,'loss','draft',$4,$5)")
        .bind(cmd.org).bind(doc).bind(&no).bind(input.business_date).bind(member).execute(&mut *tx).await?;
    save_lines(&mut tx, cmd.org, member, doc, &input.lines).await?;
    let reply = json!({"id":doc,"doc_no":no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, "loss.create", doc, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
pub async fn edit(pool: &PgPool, cmd: Command<'_>, doc: Uuid, input: Edit) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let h = head(&mut tx, cmd.org, doc).await?;
    let mut wh = warehouses(&mut tx, cmd.org, doc).await?;
    wh.extend(input.draft.lines.iter().map(|l| l.warehouse_id));
    cmd.authorize_warehouses(&mut tx, member, &mut wh, false)
        .await
        .map_err(Error::hide_denied)?;
    if let Some(reply) = cmd
        .claim(&mut tx, member, "loss.edit", doc, &digest(&(doc, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    if h.status != "draft" {
        return Err(Error::State);
    }
    let transit:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM loss_line_scope WHERE org_id=$1 AND doc_id=$2 AND dispatch_line_id IS NOT NULL)")
        .bind(cmd.org).bind(doc).fetch_one(&mut *tx).await?;
    if transit {
        return Err(Error::State);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut wh, true)
        .await?;
    sqlx::query("DELETE FROM stock_doc_line WHERE org_id=$1 AND doc_id=$2")
        .bind(cmd.org)
        .bind(doc)
        .execute(&mut *tx)
        .await?;
    save_lines(&mut tx, cmd.org, member, doc, &input.draft.lines).await?;
    sqlx::query("UPDATE stock_doc SET business_date=$3,version=version+1,last_edited_by=$4 WHERE org_id=$1 AND id=$2")
        .bind(cmd.org).bind(doc).bind(input.draft.business_date).bind(member).execute(&mut *tx).await?;
    let reply = json!({"id":doc,"status":"draft","version":h.version+1});
    cmd.finish(&mut tx, member, "loss.edit", doc, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
