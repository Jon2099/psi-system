mod maintenance;

pub use maintenance::{
    Edit, Entity, Revision, SkuEdit, UnitChange, Warehouse, edit, set_enabled, unit,
};

use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Partner {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub is_customer: bool,
    #[serde(default)]
    pub is_supplier: bool,
    #[serde(default)]
    pub is_producer: bool,
    #[serde(default)]
    pub min_delivery_days: i32,
    pub contact_ref: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub unit_code: String,
    pub measure_mode: String,
    pub base_per_unit: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sku {
    pub code: String,
    pub name: String,
    pub specification: String,
    pub base_unit: String,
    pub qty_scale: i16,
    #[serde(default = "lot_mode")]
    pub tracking_mode: String,
    #[serde(default = "yes")]
    pub expiry_required: bool,
    #[serde(default)]
    pub inspection_required: bool,
    #[serde(default = "empty_rule")]
    pub shelf_life_rule: Value,
    #[serde(default)]
    pub min_receipt_days: i32,
    #[serde(default)]
    pub min_ship_days: i32,
    #[serde(default)]
    pub warning_days: i32,
    pub storage_requirements: Option<String>,
    #[serde(default)]
    pub units: Vec<Unit>,
}
fn yes() -> bool {
    true
}
fn lot_mode() -> String {
    "lot".into()
}
fn empty_rule() -> Value {
    json!({})
}
fn nonblank(s: &str) -> bool {
    !s.trim().is_empty()
}
fn valid_policy(mode: &str, expiry: bool, scale: i16) -> bool {
    (0..=6).contains(&scale)
        && matches!(mode, "quantity" | "lot" | "serial")
        && (!expiry || mode == "lot")
        && (mode != "serial" || scale == 0)
}
impl Sku {
    fn validate(&self) -> Result<()> {
        if !nonblank(&self.code)
            || !nonblank(&self.name)
            || !nonblank(&self.base_unit)
            || !valid_policy(&self.tracking_mode, self.expiry_required, self.qty_scale)
            || self.min_receipt_days < 0
            || self.min_ship_days < 0
            || self.warning_days < 0
            || !self.shelf_life_rule.is_object()
            || (!self.expiry_required
                && (self.shelf_life_rule != empty_rule()
                    || self.min_receipt_days != 0
                    || self.min_ship_days != 0
                    || self.warning_days != 0))
        {
            return Err(Error::Invalid);
        }
        let mut names = BTreeSet::new();
        for u in &self.units {
            if !nonblank(&u.unit_code) || !names.insert(&u.unit_code) {
                return Err(Error::Invalid);
            }
            match (u.measure_mode.as_str(), u.base_per_unit.as_deref()) {
                ("fixed", Some(r)) if psi_domain::positive_or_zero(r, 6) == Ok(true) => {
                    if u.unit_code == self.base_unit && !is_one(r) {
                        return Err(Error::Invalid);
                    }
                }
                ("weighed", None) if u.unit_code != self.base_unit => {}
                _ => return Err(Error::Invalid),
            }
        }
        Ok(())
    }
}
fn is_one(raw: &str) -> bool {
    let (whole, frac) = raw.split_once('.').unwrap_or((raw, ""));
    whole.trim_start_matches('0') == "1" && frac.bytes().all(|b| b == b'0')
}
#[derive(Serialize)]
pub enum New {
    Sku(Sku),
    Partner(Partner),
    Warehouse(Warehouse),
}
impl New {
    async fn insert(&self, db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Value> {
        match self {
            Self::Partner(p) => {
                p.validate()?;
                let n=sqlx::query("INSERT INTO partner(org_id,id,code,name,is_customer,is_supplier,is_producer,min_delivery_days,contact_ref)
                    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(org_id,code) DO NOTHING")
                    .bind(org).bind(id).bind(&p.code).bind(&p.name).bind(p.is_customer).bind(p.is_supplier).bind(p.is_producer)
                    .bind(p.min_delivery_days).bind(&p.contact_ref).execute(db).await?;
                if n.rows_affected() != 1 {
                    return Err(Error::CatalogCodeDuplicate);
                }
                Ok(json!({"id":id,"code":p.code,"name":p.name,"enabled":true}))
            }
            Self::Sku(s) => {
                s.validate()?;
                let n=sqlx::query("INSERT INTO sku(org_id,id,code,name,specification,base_unit,qty_scale,tracking_mode,expiry_required,
                    inspection_required,shelf_life_rule,rule_version,min_receipt_days,min_ship_days,warning_days,storage_requirements)
                    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,1,$12,$13,$14,$15) ON CONFLICT(org_id,code) DO NOTHING")
                    .bind(org).bind(id).bind(&s.code).bind(&s.name).bind(&s.specification).bind(&s.base_unit).bind(s.qty_scale).bind(&s.tracking_mode)
                    .bind(s.expiry_required).bind(s.inspection_required).bind(&s.shelf_life_rule).bind(s.min_receipt_days).bind(s.min_ship_days)
                    .bind(s.warning_days).bind(&s.storage_requirements).execute(&mut *db).await?;
                if n.rows_affected() != 1 {
                    return Err(Error::CatalogCodeDuplicate);
                }
                sqlx::query("INSERT INTO sku_unit(org_id,sku_id,unit_code,measure_mode,base_per_unit) VALUES($1,$2,$3,'fixed',1)")
                    .bind(org).bind(id).bind(&s.base_unit).execute(&mut *db).await?;
                for unit in s.units.iter().filter(|u| u.unit_code != s.base_unit) {
                    sqlx::query("INSERT INTO sku_unit(org_id,sku_id,unit_code,measure_mode,base_per_unit) VALUES($1,$2,$3,$4,$5::text::qty)")
                        .bind(org).bind(id).bind(&unit.unit_code).bind(&unit.measure_mode).bind(&unit.base_per_unit).execute(&mut *db).await?;
                }
                Ok(
                    json!({"id":id,"code":s.code,"name":s.name,"enabled":true,"tracking_mode":s.tracking_mode,"expiry_required":s.expiry_required,"rule_version":1}),
                )
            }
            Self::Warehouse(warehouse) => warehouse.insert(db, org, id).await,
        }
    }
}
pub async fn create(pool: &PgPool, cmd: Command<'_>, input: New) -> Result<Value> {
    let action = match &input {
        New::Sku(_) => "sku.create",
        New::Partner(_) => "partner.create",
        New::Warehouse(_) => "warehouse.create",
    };
    let mut tx = pool.begin().await?;
    let member = cmd.require_capability(&mut tx, "catalog.manage").await?;
    let id = Uuid::now_v7();
    let hash = Sha256::digest(serde_json::to_vec(&input).expect("catalog serialization"));
    if let Some(reply) = cmd.claim(&mut tx, member, action, id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    let reply = input.insert(&mut tx, cmd.org, id).await?;
    cmd.finish(&mut tx, member, action, id, 201, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tracking {
    pub expected_version: i32,
    pub tracking_mode: String,
    pub expiry_required: bool,
}
pub async fn tracking(pool: &PgPool, cmd: Command<'_>, id: Uuid, input: Tracking) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let member = cmd.require_capability(&mut tx, "catalog.manage").await?;
    let (version,scale,old_mode,old_expiry,enabled):(i32,i16,String,bool,bool)=sqlx::query_as(
        "SELECT rule_version,qty_scale,tracking_mode,expiry_required,enabled FROM sku WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let hash = Sha256::digest(serde_json::to_vec(&(id, &input)).expect("tracking serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "sku.tracking_policy", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if input.expected_version != version {
        return Err(Error::Version);
    }
    if !enabled {
        return Err(Error::State);
    }
    if !valid_policy(&input.tracking_mode, input.expiry_required, scale) {
        return Err(Error::Invalid);
    }
    if sku_used(&mut tx, cmd.org, id).await? {
        return Err(Error::State);
    }
    let mut new_version = version;
    if old_mode != input.tracking_mode || old_expiry != input.expiry_required {
        new_version=sqlx::query_scalar("UPDATE sku SET tracking_mode=$3,expiry_required=$4,rule_version=rule_version+1,catalog_version=catalog_version+1,
            shelf_life_rule=CASE WHEN $4 THEN shelf_life_rule ELSE '{}'::jsonb END,
            min_receipt_days=CASE WHEN $4 THEN min_receipt_days ELSE 0 END,min_ship_days=CASE WHEN $4 THEN min_ship_days ELSE 0 END,
            warning_days=CASE WHEN $4 THEN warning_days ELSE 0 END WHERE org_id=$1 AND id=$2 RETURNING rule_version")
            .bind(cmd.org).bind(id).bind(&input.tracking_mode).bind(input.expiry_required).fetch_one(&mut *tx).await?;
    }
    let reply = json!({"id":id,"tracking_mode":input.tracking_mode,"expiry_required":input.expiry_required,"rule_version":new_version});
    cmd.finish(&mut tx, member, "sku.tracking_policy", id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

impl Partner {
    fn validate(&self) -> Result<()> {
        if !nonblank(&self.code)
            || !nonblank(&self.name)
            || self.min_delivery_days < 0
            || !(self.is_supplier || self.is_producer || self.is_customer)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

async fn sku_used(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM purchase_order_line WHERE org_id=$1 AND sku_id=$2)
        OR EXISTS(SELECT FROM sales_order_line WHERE org_id=$1 AND sku_id=$2)
        OR EXISTS(SELECT FROM lot WHERE org_id=$1 AND sku_id=$2)
        OR EXISTS(SELECT FROM count_scope WHERE org_id=$1 AND sku_id=$2)
        OR EXISTS(SELECT FROM opening_import_row WHERE org_id=$1 AND payload->>'sku_id'=$2::uuid::text)")
        .bind(org).bind(id).fetch_one(db).await?)
}
