use super::{lock_sources, terms};
use crate::command::{Command, Error, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub business_date: NaiveDate,
    pub occurred_at: Option<DateTime<Utc>>,
    pub evidence_ref: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub purchase_line_id: Uuid,
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
    pub base_qty: String,
    pub unit_qty: Option<String>,
    pub unit_code: Option<String>,
    #[serde(flatten)]
    pub identity: crate::identity::Identity,
}

pub async fn create(pool: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    validate(&input)?;
    let hash = Sha256::digest(serde_json::to_vec(&input).expect("receipt serialization"));
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut warehouses = input.lines.iter().map(|l| l.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "receipt.create", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, true)
        .await?;
    let doc_no = write_draft(&mut tx, cmd.org, member, id, &input).await?;
    let reply = json!({"id":id,"doc_no":doc_no,"status":"draft","version":1,"business_date":input.business_date});
    cmd.finish(&mut tx, member, "receipt.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub(crate) fn validate(input: &Create) -> Result<()> {
    if input.lines.is_empty()
        || input.occurred_at.is_some_and(|at| {
            at > Utc::now()
                || input
                    .evidence_ref
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty()
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) async fn write_draft(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    id: Uuid,
    input: &Create,
) -> Result<String> {
    let ids: Vec<_> = input.lines.iter().map(|l| l.purchase_line_id).collect();
    let sources = lock_sources(db, org, &ids).await?;
    let mut ordered = Vec::new();
    for (index, line) in input.lines.iter().enumerate() {
        let source = &sources[&line.purchase_line_id];
        if line.warehouse_id != source.warehouse_id || line.sku_id != source.sku_id {
            return Err(Error::Hidden);
        }
        ordered.push((
            source.sku_id,
            line.identity
                .key(&source.tracking_mode, source.expiry_required)?,
            line.identity.lot_id,
            index,
        ));
    }
    let (partner, _) = terms(&sources)?;
    let doc_no = format!("RC-{id}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,occurred_at,evidence_ref,created_by,partner_id)
        VALUES($1,$2,$3,'receipt','draft',$4,$5,$6,$7,$8)").bind(org).bind(id).bind(&doc_no).bind(input.business_date)
        .bind(input.occurred_at).bind(&input.evidence_ref).bind(member).bind(partner).execute(&mut *db).await?;
    ordered.sort_unstable();
    let arrival = input.occurred_at.unwrap_or_else(Utc::now);
    let mut serials = std::collections::BTreeSet::new();
    for (_, key, _, index) in ordered {
        let line = &input.lines[index];
        let source = &sources[&line.purchase_line_id];
        let unit = line.unit_code.as_deref().unwrap_or(&source.base_unit);
        let ratio = if unit == source.base_unit {
            Some("1")
        } else if unit == source.unit_code {
            source.ratio.as_deref()
        } else {
            return Err(Error::Invalid);
        };
        let units = line
            .unit_qty
            .as_deref()
            .or_else(|| (unit == source.base_unit).then_some(line.base_qty.as_str()))
            .ok_or(Error::Invalid)?;
        psi_domain::order_amounts(units, &line.base_qty, "0", ratio, source.qty_scale as u32)
            .map_err(|_| Error::Invalid)?;
        if source.tracking_mode == "serial" {
            if line.base_qty.trim_start_matches('0') != "1" {
                return Err(Error::Invalid);
            }
            if !serials.insert((source.sku_id, key)) {
                return Err(Error::SerialConflict);
            }
        }
        let lot = line
            .identity
            .resolve(db, org, source.sku_id, &source.tracking_mode, key, arrival)
            .await?;
        let line_id = Uuid::now_v7();
        let line_no = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,base_per_unit,sku_description,tracking_mode)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9,$10::text::qty,$11::text::qty,$12,$13)")
            .bind(org).bind(line_id).bind(id).bind(line_no).bind(source.warehouse_id).bind(source.sku_id).bind(lot)
            .bind(&line.base_qty).bind(unit).bind(units).bind(ratio).bind(&source.description).bind(&source.tracking_mode).execute(&mut *db).await?;
        sqlx::query("INSERT INTO receipt_source(org_id,doc_line_id,purchase_line_id,warehouse_id,sku_id,lot_id) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(org).bind(line_id).bind(line.purchase_line_id).bind(source.warehouse_id).bind(source.sku_id).bind(lot).execute(&mut *db).await?;
    }
    Ok(doc_no)
}
