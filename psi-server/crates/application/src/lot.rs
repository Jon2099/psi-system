use crate::command::{Command, Error, Result};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyDates {
    pub warehouse_id: Uuid,
    pub expected_version: i64,
    pub produced_on: NaiveDate,
    pub expires_on: NaiveDate,
    pub date_source: DateSource,
    pub date_rule_version: i32,
    pub evidence_ref: String,
    pub best_before_on: Option<NaiveDate>,
}

#[derive(Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    Gs1Ai17,
    Gs1Ai15Derived,
    SupplierLabel,
    Manual,
}

#[derive(sqlx::FromRow)]
struct Lot {
    version: i64,
    date_locked_at: Option<DateTime<Utc>>,
    expiry_required: bool,
    rule_version: i32,
    shelf_life_rule: Value,
}

pub async fn verify_dates(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: VerifyDates,
) -> Result<Value> {
    if input.expected_version <= 0
        || input.date_rule_version <= 0
        || input.evidence_ref.trim().is_empty()
        || input.expires_on < input.produced_on
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_inspector").await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![input.warehouse_id], true)
        .await?;
    let lot: Lot = sqlx::query_as(
        "SELECT l.version,l.date_locked_at,s.expiry_required,s.rule_version,s.shelf_life_rule
        FROM lot l JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        WHERE l.org_id=$1 AND l.id=$2 AND EXISTS (SELECT FROM stock_balance b
            WHERE b.org_id=l.org_id AND b.lot_id=l.id AND b.warehouse_id=$3)
        FOR UPDATE OF l FOR SHARE OF s",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(input.warehouse_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let hash =
        Sha256::digest(serde_json::to_vec(&(id, &input)).expect("lot verification serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "lot.verify_dates", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if lot.version != input.expected_version || lot.rule_version != input.date_rule_version {
        return Err(Error::Version);
    }
    if !lot.expiry_required || lot.date_locked_at.is_some() {
        return Err(Error::State);
    }
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM stock_balance WHERE org_id=$1 AND lot_id=$2
        AND warehouse_id=$3 AND quality='pending' AND on_hand>0)",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(input.warehouse_id)
    .fetch_one(&mut *tx)
    .await?;
    if !pending {
        return Err(Error::State);
    }
    if matches!(input.date_source, DateSource::Gs1Ai15Derived) {
        let days = lot.shelf_life_rule["best_before_to_expiry_days"]
            .as_u64()
            .ok_or(Error::Invalid)?;
        let best_before = input.best_before_on.ok_or(Error::Invalid)?;
        if best_before < input.produced_on
            || best_before.checked_add_days(Days::new(days)) != Some(input.expires_on)
        {
            return Err(Error::Invalid);
        }
    }
    let source = serde_json::to_value(input.date_source).expect("date source serialization");
    let (version, verified_at): (i64, DateTime<Utc>) = sqlx::query_as("UPDATE lot SET produced_on=$3,expires_on=$4,
        date_source=$5,date_rule_version=$6,verified_by=$7,verified_at=clock_timestamp(),version=version+1
        WHERE org_id=$1 AND id=$2 RETURNING version,verified_at")
        .bind(cmd.org).bind(id).bind(input.produced_on).bind(input.expires_on).bind(source.as_str().unwrap())
        .bind(input.date_rule_version).bind(member).fetch_one(&mut *tx).await?;
    let reply = json!({"id":id,"version":version,"warehouse_id":input.warehouse_id,"verified_by":member,
        "verified_at":verified_at,"date_source":source,"produced_on":input.produced_on,"expires_on":input.expires_on,
        "best_before_on":input.best_before_on,"date_rule_version":input.date_rule_version,"evidence_ref":input.evidence_ref});
    cmd.finish(&mut tx, member, "lot.verify_dates", id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
