mod observe;
mod post;
mod transition;
pub use observe::{Discovery, Observations, discover, record};
pub use transition::{Action, Change, transition};

use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub warehouse_id: Uuid,
    pub sku_id: Uuid,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub business_date: NaiveDate,
    pub scopes: Vec<Target>,
}
#[derive(sqlx::FromRow)]
struct Head {
    version: i64,
    status: String,
    created_by: Uuid,
}
async fn head(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Head> {
    sqlx::query_as("SELECT version,status,created_by FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='count_adjust' FOR UPDATE")
        .bind(org).bind(id).fetch_optional(db).await?.ok_or(Error::Hidden)
}
#[derive(sqlx::FromRow)]
struct Scope {
    id: Uuid,
    warehouse_id: Uuid,
    sku_id: Uuid,
    state: String,
    frozen_by: Option<Uuid>,
}
async fn scopes(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Vec<Scope>> {
    Ok(sqlx::query_as("SELECT id,warehouse_id,sku_id,state,frozen_by FROM count_scope WHERE org_id=$1 AND count_doc_id=$2 ORDER BY warehouse_id,sku_id FOR UPDATE")
        .bind(org).bind(id).fetch_all(db).await?)
}
fn digest(value: impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(&value).expect("count command serialization")).to_vec()
}
async fn bump(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "UPDATE stock_doc SET version=version+1 WHERE org_id=$1 AND id=$2 RETURNING version",
    )
    .bind(org)
    .bind(id)
    .fetch_one(db)
    .await?)
}
pub async fn create(pool: &PgPool, cmd: Command<'_>, mut input: Create) -> Result<Value> {
    input.scopes.sort();
    if input.scopes.is_empty() || input.scopes.windows(2).any(|s| s[0] == s[1]) {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let mut wh = input.scopes.iter().map(|s| s.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut wh, true)
        .await?;
    let id = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "count.create", id, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    let doc_no = format!("CT-{id}");
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,$3,'count_adjust','draft',$4,$5)")
        .bind(cmd.org).bind(id).bind(&doc_no).bind(input.business_date).bind(member).execute(&mut *tx).await?;
    for s in input.scopes {
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM sku WHERE org_id=$1 AND id=$2)")
                .bind(cmd.org)
                .bind(s.sku_id)
                .fetch_one(&mut *tx)
                .await?;
        if !known {
            return Err(Error::Invalid);
        }
        crate::stock::lock_control(&mut tx, cmd.org, s.warehouse_id, s.sku_id).await?;
        sqlx::query("INSERT INTO count_scope(org_id,id,count_doc_id,warehouse_id,sku_id,created_by) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(cmd.org).bind(Uuid::now_v7()).bind(id).bind(s.warehouse_id).bind(s.sku_id).bind(member).execute(&mut *tx).await?;
    }
    let reply = json!({"id":id,"doc_no":doc_no,"status":"draft","version":1});
    cmd.finish(&mut tx, member, "count.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
