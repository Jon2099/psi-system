use super::{Partner, nonblank, sku_used, valid_policy};
use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Entity {
    Sku,
    Partner,
    Warehouse,
}

impl Entity {
    fn table(self) -> &'static str {
        match self {
            Self::Sku => "sku",
            Self::Partner => "partner",
            Self::Warehouse => "warehouse",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub expected_version: i64,
    pub reason: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkuEdit {
    pub code: String,
    pub name: String,
    pub specification: String,
    pub base_unit: String,
    pub qty_scale: i16,
    pub inspection_required: bool,
    pub min_receipt_days: i32,
    pub min_ship_days: i32,
    pub warning_days: i32,
    pub storage_requirements: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Warehouse {
    pub code: String,
    pub name: String,
    pub timezone: String,
    pub kind: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum UnitChange {
    Set {
        unit_code: String,
        measure_mode: String,
        base_per_unit: Option<String>,
    },
    Remove {
        unit_code: String,
    },
}

#[derive(Serialize)]
pub enum Edit {
    Sku(SkuEdit),
    Partner(Partner),
    Warehouse(Warehouse),
}

#[derive(Serialize)]
enum Change {
    Edit(Edit),
    Enabled(bool),
    Unit(UnitChange),
}

fn write_error(error: sqlx::Error) -> Error {
    if error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
    {
        Error::CatalogCodeDuplicate
    } else {
        error.into()
    }
}

impl Warehouse {
    async fn validate(&self, db: &mut PgConnection, existing_kind: Option<&str>) -> Result<()> {
        if !nonblank(&self.code)
            || !nonblank(&self.name)
            || !(matches!(self.kind.as_str(), "saleable" | "quarantine")
                || self.kind == "transit" && existing_kind == Some("transit"))
        {
            return Err(Error::Invalid);
        }
        let timezone = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name=$1)",
        )
        .bind(&self.timezone)
        .fetch_one(db)
        .await?;
        if !timezone {
            return Err(Error::WarehouseTimezoneInvalid);
        }
        Ok(())
    }

    pub(super) async fn insert(&self, db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Value> {
        self.validate(db, None).await?;
        sqlx::query(
            "INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(org)
        .bind(id)
        .bind(&self.code)
        .bind(&self.name)
        .bind(&self.timezone)
        .bind(&self.kind)
        .execute(db)
        .await
        .map_err(write_error)?;
        Ok(json!({"id":id,"code":self.code,"name":self.name,"enabled":true,"catalog_version":1}))
    }
}

pub async fn edit(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    revision: Revision,
    data: Edit,
) -> Result<Value> {
    let entity = match data {
        Edit::Sku(_) => Entity::Sku,
        Edit::Partner(_) => Entity::Partner,
        Edit::Warehouse(_) => Entity::Warehouse,
    };
    change(pool, cmd, id, entity, revision, Change::Edit(data)).await
}

pub async fn set_enabled(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    entity: Entity,
    revision: Revision,
    enabled: bool,
) -> Result<Value> {
    change(pool, cmd, id, entity, revision, Change::Enabled(enabled)).await
}

pub async fn unit(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    revision: Revision,
    data: UnitChange,
) -> Result<Value> {
    change(pool, cmd, id, Entity::Sku, revision, Change::Unit(data)).await
}

async fn change(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    entity: Entity,
    revision: Revision,
    change: Change,
) -> Result<Value> {
    let reason = revision.reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 || revision.expected_version < 1 {
        return Err(Error::Invalid);
    }
    let table = entity.table();
    let operation = match &change {
        Change::Edit(_) => "edit",
        Change::Enabled(_) => "status",
        Change::Unit(_) => "unit",
    };
    let action = format!("{table}.{operation}");
    let mut tx = pool.begin().await?;
    let member = cmd.require_capability(&mut tx, "catalog.manage").await?;
    let hash =
        Sha256::digest(serde_json::to_vec(&(id, &revision, &change)).expect("catalog change"));
    if let Some(receipt) = cmd.claim(&mut tx, member, &action, id, &hash).await? {
        tx.commit().await?;
        return Ok(receipt);
    }
    let manual = if entity == Entity::Warehouse {
        " AND NOT system_managed"
    } else {
        ""
    };
    let lock = format!(
        "SELECT catalog_version,enabled,code,name FROM {table} WHERE org_id=$1 AND id=$2{manual} FOR UPDATE"
    );
    let (version, enabled, code, name): (i64, bool, String, String) = sqlx::query_as(&lock)
        .bind(cmd.org)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    if version != revision.expected_version {
        return Err(Error::Version);
    }
    let data = match change {
        Change::Edit(Edit::Sku(data)) => edit_sku(&mut tx, cmd.org, id, data).await?,
        Change::Edit(Edit::Partner(data)) => edit_partner(&mut tx, cmd.org, id, data).await?,
        Change::Edit(Edit::Warehouse(data)) => edit_warehouse(&mut tx, cmd.org, id, data).await?,
        Change::Enabled(next) => {
            if entity == Entity::Warehouse
                && enabled
                && !next
                && warehouse_busy(&mut tx, cmd.org, id).await?
            {
                return Err(Error::WarehouseInUse);
            }
            let sql = format!("UPDATE {table} SET enabled=$3 WHERE org_id=$1 AND id=$2");
            sqlx::query(&sql)
                .bind(cmd.org)
                .bind(id)
                .bind(next)
                .execute(&mut *tx)
                .await?;
            json!({"enabled":next})
        }
        Change::Unit(data) => update_unit(&mut tx, cmd.org, id, data).await?,
    };
    let bump = format!(
        "UPDATE {table} SET catalog_version=catalog_version+1 WHERE org_id=$1 AND id=$2 RETURNING catalog_version,enabled,code,name"
    );
    let (next, next_enabled, next_code, next_name): (i64, bool, String, String) =
        sqlx::query_as(&bump)
            .bind(cmd.org)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let reply = json!({"id":id,"catalog_version":next,"enabled":next_enabled,"code":next_code,
        "name":next_name,"reason":reason,"change":data,
        "previous":{"catalog_version":version,"enabled":enabled,"code":code,"name":name}});
    cmd.finish(&mut tx, member, &action, id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

async fn edit_partner(db: &mut PgConnection, org: Uuid, id: Uuid, data: Partner) -> Result<Value> {
    data.validate()?;
    sqlx::query(
        "UPDATE partner SET code=$3,name=$4,is_supplier=$5,is_customer=$6,is_producer=$7,
        min_delivery_days=$8,contact_ref=$9 WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(id)
    .bind(&data.code)
    .bind(&data.name)
    .bind(data.is_supplier)
    .bind(data.is_customer)
    .bind(data.is_producer)
    .bind(data.min_delivery_days)
    .bind(&data.contact_ref)
    .execute(db)
    .await
    .map_err(write_error)?;
    Ok(
        json!({"is_supplier":data.is_supplier,"is_customer":data.is_customer,
        "is_producer":data.is_producer,"min_delivery_days":data.min_delivery_days}),
    )
}

async fn edit_sku(db: &mut PgConnection, org: Uuid, id: Uuid, data: SkuEdit) -> Result<Value> {
    let (base, scale, mode, expiry): (String, i16, String, bool) = sqlx::query_as(
        "SELECT base_unit,qty_scale,tracking_mode,expiry_required FROM sku WHERE org_id=$1 AND id=$2",
    ).bind(org).bind(id).fetch_one(&mut *db).await?;
    if !nonblank(&data.code)
        || !nonblank(&data.name)
        || !nonblank(&data.base_unit)
        || !valid_policy(&mode, expiry, data.qty_scale)
        || data.min_receipt_days < 0
        || data.min_ship_days < 0
        || data.warning_days < 0
        || !expiry && [data.min_receipt_days, data.min_ship_days, data.warning_days] != [0; 3]
    {
        return Err(Error::Invalid);
    }
    if (data.base_unit != base || data.qty_scale != scale) && sku_used(db, org, id).await? {
        return Err(Error::CatalogStructureLocked);
    }
    if data.base_unit != base {
        sqlx::query("INSERT INTO sku_unit(org_id,sku_id,unit_code,measure_mode,base_per_unit) VALUES($1,$2,$3,'fixed',1)")
            .bind(org).bind(id).bind(&data.base_unit).execute(&mut *db).await.map_err(write_error)?;
    }
    sqlx::query("UPDATE sku SET code=$3,name=$4,specification=$5,base_unit=$6,qty_scale=$7,
        inspection_required=$8,storage_requirements=$9,min_receipt_days=$10,min_ship_days=$11,warning_days=$12,
        rule_version=rule_version+CASE WHEN (qty_scale,inspection_required,min_receipt_days,min_ship_days,warning_days)
            IS DISTINCT FROM ($7::smallint,$8::bool,$10::integer,$11::integer,$12::integer)
            OR base_unit<>$6 THEN 1 ELSE 0 END
        WHERE org_id=$1 AND id=$2")
        .bind(org).bind(id).bind(&data.code).bind(&data.name).bind(&data.specification).bind(&data.base_unit)
        .bind(data.qty_scale).bind(data.inspection_required).bind(&data.storage_requirements)
        .bind(data.min_receipt_days).bind(data.min_ship_days).bind(data.warning_days)
        .execute(&mut *db).await.map_err(write_error)?;
    if data.base_unit != base {
        sqlx::query("DELETE FROM sku_unit WHERE org_id=$1 AND sku_id=$2 AND unit_code=$3")
            .bind(org)
            .bind(id)
            .bind(base)
            .execute(&mut *db)
            .await?;
    }
    Ok(serde_json::to_value(data).expect("sku edit serialization"))
}

async fn update_unit(
    db: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    change: UnitChange,
) -> Result<Value> {
    let base: String = sqlx::query_scalar("SELECT base_unit FROM sku WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
    let code = match &change {
        UnitChange::Set { unit_code, .. } | UnitChange::Remove { unit_code } => unit_code,
    };
    if !nonblank(code) || code == &base {
        return Err(Error::Invalid);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sku_unit WHERE org_id=$1 AND sku_id=$2 AND unit_code=$3)",
    )
    .bind(org)
    .bind(id)
    .bind(code)
    .fetch_one(&mut *db)
    .await?;
    if exists && sku_used(db, org, id).await? {
        return Err(Error::CatalogStructureLocked);
    }
    match &change {
        UnitChange::Set {
            measure_mode,
            base_per_unit,
            ..
        } => {
            let valid = match (measure_mode.as_str(), base_per_unit.as_deref()) {
                ("fixed", Some(ratio)) => psi_domain::positive_or_zero(ratio, 6) == Ok(true),
                ("weighed", None) => true,
                _ => false,
            };
            if !valid {
                return Err(Error::Invalid);
            }
            sqlx::query("INSERT INTO sku_unit(org_id,sku_id,unit_code,measure_mode,base_per_unit) VALUES($1,$2,$3,$4,$5::text::qty)
                ON CONFLICT (org_id,sku_id,unit_code) DO UPDATE SET measure_mode=excluded.measure_mode,base_per_unit=excluded.base_per_unit")
                .bind(org).bind(id).bind(code).bind(measure_mode).bind(base_per_unit)
                .execute(&mut *db).await?;
        }
        UnitChange::Remove { .. } => {
            if !exists {
                return Err(Error::Hidden);
            }
            sqlx::query("DELETE FROM sku_unit WHERE org_id=$1 AND sku_id=$2 AND unit_code=$3")
                .bind(org)
                .bind(id)
                .bind(code)
                .execute(&mut *db)
                .await?;
        }
    }
    Ok(serde_json::to_value(change).expect("unit change serialization"))
}

async fn edit_warehouse(
    db: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    data: Warehouse,
) -> Result<Value> {
    let (kind, timezone): (String, String) =
        sqlx::query_as("SELECT kind,timezone FROM warehouse WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
    data.validate(db, Some(&kind)).await?;
    if data.kind != kind || data.timezone != timezone {
        let used: bool = sqlx::query_scalar("SELECT
            EXISTS(SELECT 1 FROM stock_doc_line WHERE org_id=$1 AND warehouse_id=$2)
            OR EXISTS(SELECT 1 FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2)
            OR EXISTS(SELECT 1 FROM count_scope WHERE org_id=$1 AND warehouse_id=$2)
            OR EXISTS(SELECT 1 FROM purchase_order_line WHERE org_id=$1 AND warehouse_id=$2)
            OR EXISTS(SELECT 1 FROM sales_order_line WHERE org_id=$1 AND warehouse_id=$2)
            OR EXISTS(SELECT 1 FROM transfer_line WHERE org_id=$1 AND (source_warehouse_id=$2 OR destination_warehouse_id=$2))")
            .bind(org).bind(id).fetch_one(&mut *db).await?;
        if used {
            return Err(Error::CatalogStructureLocked);
        }
    }
    sqlx::query(
        "UPDATE warehouse SET code=$3,name=$4,kind=$5,timezone=$6 WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(id)
    .bind(&data.code)
    .bind(&data.name)
    .bind(&data.kind)
    .bind(&data.timezone)
    .execute(db)
    .await
    .map_err(write_error)?;
    Ok(json!({"kind":data.kind,"timezone":data.timezone}))
}

async fn warehouse_busy(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT
        EXISTS(SELECT 1 FROM stock_balance WHERE org_id=$1 AND warehouse_id=$2 AND on_hand>0)
        OR EXISTS(SELECT 1 FROM count_scope WHERE org_id=$1 AND warehouse_id=$2 AND state IN ('draft','frozen'))
        OR EXISTS(SELECT 1 FROM purchase_order_line l JOIN purchase_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
            WHERE l.org_id=$1 AND l.warehouse_id=$2 AND o.status IN ('draft','confirmed') AND l.received+l.closed<l.ordered)
        OR EXISTS(SELECT 1 FROM sales_order_line l JOIN sales_order o ON (o.org_id,o.id)=(l.org_id,l.order_id)
            WHERE l.org_id=$1 AND l.warehouse_id=$2 AND o.status IN ('draft','confirmed') AND l.shipped+l.closed<l.ordered)
        OR EXISTS(SELECT 1 FROM stock_doc_line l JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
            WHERE l.org_id=$1 AND l.warehouse_id=$2 AND d.status IN ('draft','submitted','approved'))
        OR EXISTS(SELECT 1 FROM transfer_line t JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.dispatch_line_id)
            JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id)
            WHERE t.org_id=$1 AND (t.source_warehouse_id=$2 OR t.destination_warehouse_id=$2)
            AND (d.status='draft' OR d.status='posted' AND t.received+t.sent_back+t.lost<t.dispatched))")
        .bind(org).bind(id).fetch_one(db).await?)
}
