mod post;
pub mod read;
mod validate;
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub source_ref: String,
    pub business_date: NaiveDate,
    pub total_minor: String,
    pub rows: Vec<Value>,
}
#[derive(sqlx::FromRow)]
struct Head {
    status: String,
    version: i64,
    business_date: NaiveDate,
    total_minor: Option<i64>,
    requested_by: Uuid,
    approved_by: Option<Uuid>,
    source_ref: String,
}
#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    row_no: i32,
    payload: Value,
    validated_facts: Option<Value>,
    status: String,
}
fn digest(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable opening data")).to_vec()
}
fn warehouse(v: &Value) -> Result<Uuid> {
    serde_json::from_value(v["warehouse_id"].clone()).map_err(|_| Error::Invalid)
}

pub async fn create(db: &PgPool, cmd: Command<'_>, mut input: Create) -> Result<Value> {
    const FIELDS: &[&str] = &[
        "warehouse_id",
        "sku_id",
        "unit_code",
        "unit_qty",
        "base_qty",
        "base_per_unit",
        "quality",
        "input_value_minor",
        "reason",
        "zero_value_reason",
        "evidence_ref",
        "supplier_id",
        "date_source",
        "date_rule_version",
        "lot_id",
        "internal_no",
        "producer_id",
        "supplier_lot_no",
        "produced_on",
        "expires_on",
        "serial_no",
    ];
    const MAX_IMPORT_ROWS: usize = 2_000;
    if !(1..=MAX_IMPORT_ROWS).contains(&input.rows.len())
        || input.source_ref.trim().is_empty()
        || !input.total_minor.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Invalid);
    }
    let total = input
        .total_minor
        .parse::<i64>()
        .map_err(|_| Error::Invalid)?;
    let mut warehouses = Vec::new();
    for row in &mut input.rows {
        if row.as_object().is_none_or(|m| {
            m.iter()
                .any(|(k, v)| !FIELDS.contains(&k.as_str()) || v.is_object() || v.is_array())
        }) {
            return Err(Error::Invalid);
        }
        for field in [
            "warehouse_id",
            "sku_id",
            "lot_id",
            "supplier_id",
            "producer_id",
        ] {
            if let Some(id) = row[field].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                row[field] = json!(id);
            }
        }
        warehouses.push(warehouse(row)?);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_capability(&mut tx, "opening.import").await?;
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    let id = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "opening.create", id, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    let n = i32::try_from(input.rows.len()).map_err(|_| Error::Invalid)?;
    let inserted=sqlx::query("INSERT INTO opening_import(org_id,id,kind,status,source_ref,source_hash,total_rows,total_minor,requested_by,business_date)
        VALUES($1,$2,'stock','draft',$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING").bind(cmd.org).bind(id).bind(&input.source_ref)
        .bind(digest(&(input.business_date,total,&input.rows))).bind(n).bind(total).bind(member).bind(input.business_date).execute(&mut *tx).await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::State);
    }
    for (i, row) in input.rows.into_iter().enumerate() {
        sqlx::query("INSERT INTO opening_import_row(org_id,id,import_id,row_no,payload,status) VALUES($1,$2,$3,$4,$5,'pending')")
            .bind(cmd.org).bind(Uuid::now_v7()).bind(id).bind(i as i32+1).bind(row).execute(&mut *tx).await?;
    }
    let reply = json!({"import_id":id,"status":"draft","version":1,"total_rows":n});
    cmd.finish(&mut tx, member, "opening.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

#[derive(Clone, Copy)]
pub enum Action {
    Validate,
    Approve,
    Post,
    Cancel,
}
impl Action {
    fn config(self) -> (&'static str, &'static str) {
        match self {
            Self::Validate => ("opening.validate", "opening.import"),
            Self::Approve => ("opening.approve", "opening.approve"),
            Self::Post => ("opening.post", "opening.post"),
            Self::Cancel => ("opening.cancel", "opening.import"),
        }
    }
}
pub async fn transition(
    db: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    version: i64,
    action: Action,
) -> Result<Value> {
    let (name, permission) = action.config();
    if version <= 0 {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    if matches!(action, Action::Post) {
        sqlx::query("SELECT id FROM organization WHERE id=$1 FOR NO KEY UPDATE")
            .bind(cmd.org)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Hidden)?;
    }
    let member = cmd.require_capability(&mut tx, permission).await?;
    let head:Head=sqlx::query_as("SELECT status,version,business_date,total_minor,requested_by,approved_by,source_ref FROM opening_import
        WHERE org_id=$1 AND id=$2 FOR UPDATE").bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let rows:Vec<Stored>=sqlx::query_as("SELECT id,row_no,payload,status,validated_facts FROM opening_import_row WHERE org_id=$1 AND import_id=$2 ORDER BY row_no FOR UPDATE")
        .bind(cmd.org).bind(id).fetch_all(&mut *tx).await?;
    let mut warehouses = rows
        .iter()
        .map(|r| warehouse(&r.payload))
        .collect::<Result<Vec<_>>>()?;
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await?;
    if let Some(reply) = cmd
        .claim(&mut tx, member, name, id, &digest(&(id, version)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if head.version != version {
        return Err(Error::Version);
    }
    let mut reply = json!({"import_id":id,"version":version+1,"total_rows":rows.len()});
    let status = match action {
        Action::Validate if head.status == "draft" => {
            validate_batch(&mut tx, cmd.org, id, &head, &rows, &mut reply).await?
        }
        Action::Approve if head.status == "validated" => {
            if head.requested_by == member {
                return Err(Error::Denied);
            }
            validated(&mut tx, cmd.org, &head, &rows).await?;
            sqlx::query("UPDATE opening_import SET approved_by=$3,approved_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
                .bind(cmd.org).bind(id).bind(member).execute(&mut *tx).await?;
            "approved"
        }
        Action::Post if head.status == "approved" => {
            let prepared = validated(&mut tx, cmd.org, &head, &rows).await?;
            let result = post::apply(&mut tx, cmd.org, id, member, &head, &rows, prepared).await?;
            reply["stock_doc_id"] = json!(result.doc);
            reply["posting_id"] = json!(result.posting);
            reply["rows"] = json!(result.rows);
            "posted"
        }
        Action::Cancel
            if matches!(
                head.status.as_str(),
                "draft" | "validated" | "approved" | "failed"
            ) =>
        {
            "cancelled"
        }
        _ => return Err(Error::State),
    };
    if !matches!(action, Action::Post) {
        sqlx::query(
            "UPDATE opening_import SET status=$3,version=version+1 WHERE org_id=$1 AND id=$2",
        )
        .bind(cmd.org)
        .bind(id)
        .bind(status)
        .execute(&mut *tx)
        .await?;
    }
    reply["status"] = json!(status);
    cmd.finish(&mut tx, member, name, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

async fn validate_batch(
    db: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    head: &Head,
    rows: &[Stored],
    reply: &mut Value,
) -> Result<&'static str> {
    sqlx::query("UPDATE opening_import SET status='validating' WHERE org_id=$1 AND id=$2")
        .bind(org)
        .bind(id)
        .execute(&mut *db)
        .await?;
    let mut checks = validate::Checks::default();
    let mut errors = Vec::new();
    let mut total = 0i128;
    for row in rows {
        let result = checks.row(db, org, head, row).await?;
        let (state, code, facts) = match result {
            Ok(prepared) => {
                total += i128::from(prepared.value);
                ("valid", None, Some(prepared.facts))
            }
            Err(code) => {
                errors.push(json!({"row_id":row.id,"row_no":row.row_no,"error_code":code}));
                ("invalid", Some(code), None)
            }
        };
        sqlx::query("UPDATE opening_import_row SET status=$3,error_code=$4,error_detail=$4,validated_facts=$5,updated_at=now(),version=version+1
            WHERE org_id=$1 AND id=$2").bind(org).bind(row.id).bind(state).bind(code).bind(facts).execute(&mut *db).await?;
    }
    let valid = errors.is_empty() && head.total_minor.map(i128::from) == Some(total);
    let batch_error = (errors.is_empty() && !valid).then_some("SOURCE_TOTAL_MISMATCH");
    if let Some(code) = batch_error {
        reply["error_code"] = json!(code);
    }
    sqlx::query(
        "UPDATE opening_import SET error_rows=$3,validation_error=$4 WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(id)
    .bind(errors.len() as i32)
    .bind(batch_error)
    .execute(db)
    .await?;
    reply["errors"] = json!(errors);
    Ok(if valid { "validated" } else { "failed" })
}
async fn validated(
    db: &mut PgConnection,
    org: Uuid,
    head: &Head,
    rows: &[Stored],
) -> Result<Vec<validate::Prepared>> {
    let mut checks = validate::Checks::default();
    let mut total = 0i128;
    let mut prepared = Vec::with_capacity(rows.len());
    for row in rows {
        let p = checks
            .row(db, org, head, row)
            .await?
            .map_err(|_| Error::State)?;
        if row.status != "valid" || row.validated_facts.as_ref() != Some(&p.facts) {
            return Err(Error::State);
        }
        total += i128::from(p.value);
        prepared.push(p);
    }
    if prepared.is_empty() || head.total_minor.map(i128::from) != Some(total) {
        return Err(Error::State);
    }
    Ok(prepared)
}
