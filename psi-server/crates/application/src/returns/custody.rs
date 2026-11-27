use super::{Create, Kind, Line, digest, post::LockedDoc, write_draft};
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    pub warehouse_id: Uuid,
    pub custody_tag: String,
    pub description: String,
    pub unit_code: String,
    pub quantity: String,
    pub evidence_ref: String,
}
pub async fn register(pool: &PgPool, cmd: Command<'_>, input: Register) -> Result<Value> {
    if [
        &input.custody_tag,
        &input.description,
        &input.unit_code,
        &input.evidence_ref,
    ]
    .iter()
    .any(|v| v.trim().is_empty())
        || psi_domain::positive_or_zero(&input.quantity, 6) != Ok(true)
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut warehouses = vec![input.warehouse_id];
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let candidate = Uuid::now_v7();
    let inserted=sqlx::query("INSERT INTO unidentified_return(org_id,id,warehouse_id,custody_tag,description,unit_code,quantity,evidence_ref,received_by)
        VALUES($1,$2,$3,$4,$5,$6,$7::text::qty,$8,$9) ON CONFLICT(org_id,custody_tag) DO NOTHING")
        .bind(cmd.org).bind(candidate).bind(input.warehouse_id).bind(&input.custody_tag).bind(&input.description).bind(&input.unit_code)
        .bind(&input.quantity).bind(&input.evidence_ref).bind(member).execute(&mut *tx).await?.rows_affected()>0;
    let (id,version,claimed,same):(Uuid,i64,bool,bool)=sqlx::query_as("SELECT u.id,u.version,u.claimed_line_id IS NOT NULL,
        (u.warehouse_id,u.description,u.unit_code,u.quantity,u.evidence_ref)=($4,$5,$6,$7::text::qty,$8)
        FROM unidentified_return u JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(u.org_id,u.warehouse_id) AND g.member_id=$3
        WHERE u.org_id=$1 AND u.custody_tag=$2 FOR SHARE OF u,g").bind(cmd.org).bind(&input.custody_tag).bind(member).bind(input.warehouse_id)
        .bind(&input.description).bind(&input.unit_code).bind(&input.quantity).bind(&input.evidence_ref).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    if !same {
        return Err(Error::Conflict);
    }
    let action = "unidentified_return.register";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let reply = json!({"id":id,"status":if claimed{"claimed"}else{"unclaimed"},"version":version});
    if inserted {
        cmd.finish(&mut tx, member, action, id, 201, &reply).await?
    } else {
        cmd.save_response(&mut tx, member, action, 201, &reply)
            .await?
    }
    tx.commit().await?;
    Ok(reply)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub expected_version: i64,
    pub original_line_id: Uuid,
    pub lot_id: Option<Uuid>,
    pub serial_no: Option<String>,
    pub unit_code: Option<String>,
    pub unit_qty: Option<String>,
    pub base_qty: Option<String>,
    pub business_date: Option<NaiveDate>,
}
pub async fn claim(pool: &PgPool, cmd: Command<'_>, id: Uuid, mut input: Claim) -> Result<Value> {
    if input.expected_version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let (warehouse,version,claimed,evidence,observed_unit,observed_qty):(Uuid,i64,bool,String,String,String)=sqlx::query_as("SELECT u.warehouse_id,u.version,u.claimed_line_id IS NOT NULL,u.evidence_ref,u.unit_code,u.quantity::text
        FROM unidentified_return u JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(u.org_id,u.warehouse_id) AND g.member_id=$3
        WHERE u.org_id=$1 AND u.id=$2 FOR UPDATE OF u").bind(org).bind(id).bind(member).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let (original_wh,sku_id,posted_shipment,date,original_unit,base_unit):(Uuid,Uuid,bool,NaiveDate,String,String)=sqlx::query_as("SELECT l.warehouse_id,l.sku_id,d.kind='shipment' AND d.status='posted',(now() AT TIME ZONE w.timezone)::date,l.unit_code,s.base_unit
        FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
        JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id) JOIN warehouse w ON (w.org_id,w.id)=(l.org_id,l.warehouse_id) JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.id) AND g.member_id=$3
        WHERE l.org_id=$1 AND l.id=$2").bind(org).bind(input.original_line_id).bind(member).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let mut warehouses = vec![warehouse, original_wh];
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let action = "unidentified_return.claim";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &digest(&(id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if claimed {
        return Err(Error::State);
    }
    if version != input.expected_version {
        return Err(Error::Version);
    }
    if !posted_shipment {
        return Err(Error::Invalid);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    // Keep the observed package count in the return history even when the claim supplies a scale weight.
    if observed_unit == original_unit
        && observed_unit != base_unit
        && input.unit_code.as_deref().unwrap_or(&base_unit) == base_unit
    {
        let base = input.base_qty.as_deref().ok_or(Error::Invalid)?;
        if let Some(units) = &input.unit_qty {
            if psi_domain::positive_or_zero(units, 6) != Ok(true)
                || psi_domain::positive_or_zero(base, 6) != Ok(true)
            {
                return Err(Error::Invalid);
            }
            let same: bool = sqlx::query_scalar("SELECT $1::text::qty=$2::text::qty")
                .bind(units)
                .bind(base)
                .fetch_one(&mut *tx)
                .await?;
            if !same {
                return Err(Error::Invalid);
            }
        }
        input.unit_code = Some(observed_unit);
        input.unit_qty = Some(observed_qty);
    }
    let doc = Uuid::now_v7();
    let ret = Create {
        business_date: input.business_date.unwrap_or(date),
        reason: Some("待认领退件核实入库".into()),
        evidence_ref: Some(evidence),
        lines: vec![Line {
            original_line_id: input.original_line_id,
            warehouse_id: original_wh,
            sku_id,
            lot_id: input.lot_id,
            serial_no: input.serial_no,
            bucket_id: None,
            base_qty: input.base_qty,
            unit_code: input.unit_code,
            unit_qty: input.unit_qty,
            quality: None,
        }],
    };
    write_draft(&mut tx, org, member, Kind::Sales, doc, &ret).await?;
    let (claimed_line,whole):(Uuid,bool)=sqlx::query_as("SELECT l.id,CASE WHEN u.unit_code=l.unit_code THEN u.quantity=l.unit_qty
        WHEN u.unit_code=s.base_unit THEN u.quantity=l.base_qty
        ELSE coalesce(su.measure_mode='fixed' AND round(u.quantity*su.base_per_unit,s.qty_scale)=l.base_qty,false) END
        FROM unidentified_return u JOIN stock_doc_line l ON l.org_id=u.org_id AND l.doc_id=$3
        JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id) LEFT JOIN sku_unit su ON (su.org_id,su.sku_id,su.unit_code)=(s.org_id,s.id,u.unit_code)
        WHERE u.org_id=$1 AND u.id=$2").bind(org).bind(id).bind(doc).fetch_one(&mut *tx).await?;
    if !whole {
        return Err(Error::Invalid);
    }
    let posting = LockedDoc::load(&mut tx, org, doc, Kind::Sales)
        .await?
        .apply(&mut tx, &cmd, member, None)
        .await?;
    sqlx::query("UPDATE unidentified_return SET claimed_line_id=$3,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(org).bind(id).bind(claimed_line).execute(&mut *tx).await?;
    let reply = json!({"id":id,"status":"claimed","version":version+1,"return_id":doc,"original_line_id":input.original_line_id,
        "claimed_line_id":claimed_line,"posting_id":posting["posting_id"]});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
