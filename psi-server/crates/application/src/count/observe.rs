use super::{bump, digest, head, scopes};
use crate::{
    command::{Command, Error, Result},
    identity::Identity,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reading {
    pub scope_id: Uuid,
    pub bucket_id: Uuid,
    pub actual_qty: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observations {
    pub expected_version: i64,
    #[serde(default)]
    pub results: Vec<Reading>,
    #[serde(default)]
    pub empty_scope_ids: Vec<Uuid>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    pub expected_version: i64,
    pub scope_id: Uuid,
    pub actual_qty: String,
    pub quality: String,
    #[serde(flatten)]
    pub identity: Identity,
}

pub async fn record(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: Observations,
) -> Result<Value> {
    if input.expected_version < 1 || (input.results.is_empty() && input.empty_scope_ids.is_empty())
    {
        return Err(Error::Invalid);
    }
    let empty: BTreeSet<_> = input.empty_scope_ids.iter().copied().collect();
    let buckets: BTreeSet<_> = input.results.iter().map(|r| r.bucket_id).collect();
    if empty.len() != input.empty_scope_ids.len()
        || buckets.len() != input.results.len()
        || input.results.iter().any(|r| empty.contains(&r.scope_id))
    {
        return Err(Error::Invalid);
    }
    let wanted: BTreeSet<_> = input
        .results
        .iter()
        .map(|r| r.scope_id)
        .chain(empty.iter().copied())
        .collect();
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let h = head(&mut tx, cmd.org, id).await?;
    let selected: Vec<_> = scopes(&mut tx, cmd.org, id)
        .await?
        .into_iter()
        .filter(|s| wanted.contains(&s.id))
        .collect();
    if selected.len() != wanted.len() {
        return Err(Error::Hidden);
    }
    cmd.authorize_warehouses(
        &mut tx,
        member,
        &mut selected.iter().map(|s| s.warehouse_id).collect(),
        false,
    )
    .await
    .map_err(Error::hide_denied)?;
    let action = "count.record";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &digest((id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    if h.status != "draft" || selected.iter().any(|s| s.state != "frozen") {
        return Err(Error::State);
    }
    for r in &input.results {
        let (mode,scale):(String,i16)=sqlx::query_as("SELECT b.tracking_mode,s.qty_scale FROM count_result cr
            JOIN stock_balance b ON (b.org_id,b.id)=(cr.org_id,cr.bucket_id) JOIN sku s ON (s.org_id,s.id)=(b.org_id,b.sku_id)
            WHERE cr.org_id=$1 AND cr.scope_id=$2 AND cr.bucket_id=$3").bind(cmd.org).bind(r.scope_id).bind(r.bucket_id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
        psi_domain::positive_or_zero(&r.actual_qty, scale as u32).map_err(|_| Error::Invalid)?;
        if mode == "serial" && !matches!(r.actual_qty.trim_start_matches('0'), "" | "1") {
            return Err(Error::Invalid);
        }
        sqlx::query("UPDATE count_result SET actual_qty=$4::text::qty,counted_by=$5,counted_at=clock_timestamp(),estimated_value_minor=NULL,version=version+1
            WHERE org_id=$1 AND scope_id=$2 AND bucket_id=$3").bind(cmd.org).bind(r.scope_id).bind(r.bucket_id).bind(&r.actual_qty).bind(member).execute(&mut *tx).await?;
    }
    for scope in empty {
        let changed=sqlx::query("UPDATE count_scope SET empty_checked_by=$3,empty_checked_at=clock_timestamp(),version=version+1
            WHERE org_id=$1 AND id=$2 AND NOT EXISTS(SELECT FROM count_result WHERE org_id=$1 AND scope_id=$2)").bind(cmd.org).bind(scope).bind(member).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::State);
        }
    }
    let reply = json!({"id":id,"version":bump(&mut tx,cmd.org,id).await?,"results":input.results,"empty_scope_ids":input.empty_scope_ids});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
pub async fn discover(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: Discovery,
) -> Result<Value> {
    if input.expected_version < 1
        || !matches!(
            input.quality.as_str(),
            "qualified" | "pending" | "quarantined"
        )
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let h = head(&mut tx, cmd.org, id).await?;
    let s = scopes(&mut tx, cmd.org, id)
        .await?
        .into_iter()
        .find(|s| s.id == input.scope_id)
        .ok_or(Error::Hidden)?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![s.warehouse_id], false)
        .await
        .map_err(Error::hide_denied)?;
    let action = "count.discover";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &digest((id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    if h.status != "draft" || s.state != "frozen" {
        return Err(Error::State);
    }
    let (mode,scale,expiry):(String,i16,bool)=sqlx::query_as("SELECT tracking_mode,qty_scale,expiry_required FROM sku WHERE org_id=$1 AND id=$2 FOR SHARE")
        .bind(cmd.org).bind(s.sku_id).fetch_one(&mut *tx).await?;
    if psi_domain::positive_or_zero(&input.actual_qty, scale as u32) != Ok(true)
        || (mode == "serial" && input.actual_qty.trim_start_matches('0') != "1")
    {
        return Err(Error::Invalid);
    }
    let key = input.identity.key(&mode, expiry)?;
    let now = Utc::now();
    let lot = input
        .identity
        .resolve(&mut tx, cmd.org, s.sku_id, &mode, key, now)
        .await?;
    crate::stock::lock_control(&mut tx, cmd.org, s.warehouse_id, s.sku_id).await?;
    let (quality, _, _): (String, String, bool) =
        sqlx::query_as(include_str!("../receipt/quality.sql"))
            .bind(cmd.org)
            .bind(s.sku_id)
            .bind(lot)
            .bind(s.warehouse_id)
            .bind(now)
            .bind(now)
            .fetch_one(&mut *tx)
            .await?;
    if (quality == "quarantined" && input.quality != "quarantined")
        || (quality == "pending" && input.quality == "qualified")
    {
        return Err(Error::State);
    }
    let bucket: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality)
        VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(cmd.org)
    .bind(Uuid::now_v7())
    .bind(s.warehouse_id)
    .bind(s.sku_id)
    .bind(lot)
    .bind(&mode)
    .bind(&input.quality)
    .fetch_optional(&mut *tx)
    .await?;
    let bucket = bucket.ok_or(Error::State)?;
    sqlx::query("INSERT INTO count_result(org_id,scope_id,bucket_id,warehouse_id,sku_id,lot_id,book_qty,actual_qty,counted_by,counted_at)
        VALUES($1,$2,$3,$4,$5,$6,0,$7::text::qty,$8,clock_timestamp())").bind(cmd.org).bind(s.id).bind(bucket).bind(s.warehouse_id)
        .bind(s.sku_id).bind(lot).bind(&input.actual_qty).bind(member).execute(&mut *tx).await?;
    sqlx::query("UPDATE count_scope SET empty_checked_by=NULL,empty_checked_at=NULL,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(cmd.org).bind(s.id).execute(&mut *tx).await?;
    let reply = json!({"id":id,"version":bump(&mut tx,cmd.org,id).await?,"scope_id":s.id,"bucket_id":bucket,"actual_qty":input.actual_qty,"quality":input.quality});
    cmd.finish(&mut tx, member, action, id, 201, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
