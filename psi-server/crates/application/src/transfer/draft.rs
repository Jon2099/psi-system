use super::{Posting, digest, routes, valid_quantity};
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub bucket_id: Uuid,
    pub base_qty: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub business_date: NaiveDate,
    pub source_warehouse_id: Uuid,
    pub destination_warehouse_id: Uuid,
    pub lines: Vec<Pick>,
}

pub async fn create(pool: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    let source = input.source_warehouse_id;
    let dest = input.destination_warehouse_id;
    if source == dest || input.lines.is_empty() {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![source], false)
        .await
        .map_err(Error::hide_denied)?;
    let doc = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "transfer.create", doc, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    let enabled:i64=sqlx::query_scalar("SELECT count(*) FROM (SELECT id FROM warehouse WHERE org_id=$1 AND id=ANY($2) AND enabled AND NOT system_managed AND kind<>'transit' ORDER BY id FOR SHARE) w")
        .bind(org).bind([source,dest]).fetch_one(&mut *tx).await?;
    if enabled != 2 {
        return Err(Error::Invalid);
    }
    let no = format!("TF-{doc}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,$3,'transfer_dispatch','draft',$4,$5)")
        .bind(org).bind(doc).bind(&no).bind(input.business_date).bind(member).execute(&mut *tx).await?;
    let mut lines = Vec::new();
    for (index, pick) in input.lines.iter().enumerate() {
        let (sku,lot,mode,scale):(Uuid,Uuid,String,i16)=sqlx::query_as("SELECT b.sku_id,b.lot_id,b.tracking_mode,s.qty_scale FROM stock_balance b JOIN sku s ON (s.org_id,s.id)=(b.org_id,b.sku_id)
            WHERE b.org_id=$1 AND b.id=$2 AND b.warehouse_id=$3").bind(org).bind(pick.bucket_id).bind(source).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
        valid_quantity(&pick.base_qty, scale, &mode)?;
        let line = Uuid::now_v7();
        let transit = Uuid::now_v7();
        sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind,system_managed)
            SELECT org_id,$2,$3,$4,timezone,'transit',true FROM warehouse WHERE org_id=$1 AND id=$5")
            .bind(org).bind(transit).bind(format!("T-{transit}")).bind(format!("{no} 在途 {}",index+1)).bind(source).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,base_per_unit,sku_description,tracking_mode)
            SELECT $1,$2,$3,$4,$5,id,$7,$8::text::qty,base_unit,$8::text::qty,1,concat_ws(' ',name,specification),tracking_mode FROM sku WHERE org_id=$1 AND id=$6")
            .bind(org).bind(line).bind(doc).bind(i32::try_from(index+1).map_err(|_|Error::Invalid)?).bind(source).bind(sku).bind(lot).bind(&pick.base_qty).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO transfer_line(org_id,dispatch_line_id,source_warehouse_id,destination_warehouse_id,transit_warehouse_id,sku_id,lot_id,dispatched,planned_bucket_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8::text::qty,$9)").bind(org).bind(line).bind(source).bind(dest).bind(transit).bind(sku).bind(lot).bind(&pick.base_qty).bind(pick.bucket_id).execute(&mut *tx).await?;
        lines.push(line);
    }
    let reply = json!({"id":doc,"doc_no":no,"status":"draft","version":1,"line_ids":lines});
    cmd.finish(&mut tx, member, "transfer.create", doc, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DraftAction {
    Dispatch,
    Cancel,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub expected_version: i64,
    pub reason: Option<String>,
}
pub async fn change(
    pool: &PgPool,
    cmd: Command<'_>,
    doc: Uuid,
    action: DraftAction,
    input: Decision,
) -> Result<Value> {
    let version = input.expected_version;
    if version < 1
        || (action == DraftAction::Cancel
            && input.reason.as_deref().unwrap_or("").trim().is_empty())
        || (action == DraftAction::Dispatch && input.reason.is_some())
    {
        return Err(Error::Invalid);
    }
    let verb = match action {
        DraftAction::Dispatch => "transfer.dispatch",
        DraftAction::Cancel => "transfer.cancel",
    };
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let (state,current):(String,i64)=sqlx::query_as("SELECT status,version FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='transfer_dispatch' FOR UPDATE")
        .bind(org).bind(doc).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let rows = routes(&mut tx, org, doc, None).await?;
    if rows.is_empty() {
        return Err(Error::Hidden);
    }
    let mut sources = rows.iter().map(|r| r.source).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut sources, false)
        .await
        .map_err(Error::hide_denied)?;
    if let Some(reply) = cmd
        .claim(&mut tx, member, verb, doc, &digest((doc, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if version != current {
        return Err(Error::Version);
    }
    if state != "draft" {
        return Err(Error::State);
    }
    if action == DraftAction::Cancel {
        sqlx::query("UPDATE stock_doc SET status='cancelled',reason=$3,version=version+1 WHERE org_id=$1 AND id=$2")
            .bind(org).bind(doc).bind(&input.reason).execute(&mut *tx).await?;
        let reply = json!({"id":doc,"status":"cancelled","version":current+1});
        cmd.finish(&mut tx, member, verb, doc, 200, &reply).await?;
        tx.commit().await?;
        return Ok(reply);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut sources, true)
        .await?;
    let ends: Vec<_> = rows
        .iter()
        .map(|r| r.destination)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let active=sqlx::query_scalar::<_,Uuid>("SELECT id FROM warehouse WHERE org_id=$1 AND id=ANY($2) AND enabled AND NOT system_managed AND kind<>'transit' ORDER BY id FOR SHARE")
        .bind(org).bind(&ends).fetch_all(&mut *tx).await?;
    if active != ends {
        return Err(Error::State);
    }
    let lots = rows.iter().map(|r| r.lot).collect::<Vec<_>>();
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) ORDER BY id FOR UPDATE")
        .bind(org)
        .bind(lots)
        .fetch_all(&mut *tx)
        .await?;
    for (wh, sku) in rows
        .iter()
        .flat_map(|r| [(r.source, r.sku), (r.transit, r.sku)])
        .collect::<BTreeSet<_>>()
    {
        crate::stock::lock_scope(&mut tx, org, wh, sku).await?;
    }
    let p = Posting::start(&mut tx, org, doc, member).await?;
    for r in rows {
        let source = r.planned_bucket.ok_or(Error::State)?;
        let target = r.bucket(&mut tx, org, r.transit, &r.quality).await?;
        let cost = sqlx::query_scalar(include_str!("../issue_cost.sql"))
            .bind(org)
            .bind(source)
            .bind(p.id)
            .bind(&r.qty)
            .bind(false)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Insufficient)?;
        p.move_into(&mut tx, r.line, source, target, &r.qty, cost)
            .await?;
    }
    p.seal(&mut tx).await?;
    let reply = json!({"id":doc,"status":"posted","version":current+1,"posting_id":p.id});
    cmd.finish(&mut tx, member, verb, doc, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
