use crate::command::{Command, Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

pub mod storage;
pub const LOT_SQL: &str = include_str!("trace_lot.sql");
pub const ROWS_SQL: &str = include_str!("trace_rows.sql");

#[derive(FromRow, Serialize)]
pub struct TraceRow {
    pub id: Uuid,
    pub kind: String,
    #[serde(flatten)]
    pub detail: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub warehouse_ids: Vec<Uuid>,
    #[serde(default)]
    pub include_cost: bool,
    #[serde(default)]
    pub include_contacts: bool,
}

#[derive(FromRow)]
pub struct Scope {
    pub org_id: Uuid,
    pub member_id: Uuid,
    pub lot_id: Uuid,
    pub warehouse_ids: Vec<Uuid>,
    pub include_cost: bool,
    pub include_contacts: bool,
}

impl Scope {
    pub async fn contact_cases(&self, db: &mut PgConnection) -> sqlx::Result<Option<Vec<Uuid>>> {
        sqlx::query_scalar(include_str!("trace_export_scope.sql"))
            .bind(self.org_id)
            .bind(self.member_id)
            .bind(self.lot_id)
            .bind(&self.warehouse_ids)
            .bind(self.include_cost)
            .bind(self.include_contacts)
            .fetch_optional(db)
            .await
    }

    pub async fn lot(&self, db: &mut PgConnection) -> sqlx::Result<Option<Value>> {
        sqlx::query_scalar(LOT_SQL)
            .bind(self.org_id)
            .bind(self.member_id)
            .bind(self.lot_id)
            .bind(&self.warehouse_ids)
            .bind("lot")
            .fetch_optional(db)
            .await
    }
}

pub async fn request(
    db: &PgPool,
    cmd: Command<'_>,
    lot_id: Uuid,
    mut input: Request,
) -> Result<Value> {
    input.warehouse_ids.sort_unstable();
    input.warehouse_ids.dedup();
    if input.warehouse_ids.is_empty() {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let member = cmd.require_capability(&mut tx, "trace.export").await?;
    let scope = Scope {
        org_id: cmd.org,
        member_id: member,
        lot_id,
        warehouse_ids: input.warehouse_ids,
        include_cost: input.include_cost,
        include_contacts: input.include_contacts,
    };
    if scope.contact_cases(&mut tx).await?.is_none() {
        return Err(Error::Denied);
    }
    if scope.lot(&mut tx).await?.is_none() {
        return Err(Error::Hidden);
    }
    let id = Uuid::now_v7();
    let action = "trace_export.request";
    let hash: Vec<u8> = sqlx::query_scalar("SELECT sha256($1::text::bytea)")
        .bind(
            json!([
                lot_id,
                scope.warehouse_ids,
                scope.include_cost,
                scope.include_contacts
            ])
            .to_string(),
        )
        .fetch_one(&mut *tx)
        .await?;
    if let Some(reply) = cmd.claim(&mut tx, member, action, id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('trace-export:' || $1::text || ':' || $2::text,0))")
        .bind(cmd.org).bind(member).execute(&mut *tx).await?;
    let requested_at: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    let recent:i64 = sqlx::query_scalar(
        "SELECT count(*) FROM trace_export WHERE org_id=$1 AND member_id=$2 AND requested_at>=$3::timestamptz-interval '1 hour'",
    ).bind(cmd.org).bind(member).bind(requested_at).fetch_one(&mut *tx).await?;
    if recent >= 10 {
        return Err(Error::RateLimited);
    }
    let expires_at:DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO trace_export (org_id,id,member_id,lot_id,warehouse_ids,include_cost,include_contacts,requested_at,expires_at)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$8::timestamptz+interval '24 hours') RETURNING expires_at",
    ).bind(cmd.org).bind(id).bind(member).bind(lot_id).bind(&scope.warehouse_ids)
        .bind(scope.include_cost).bind(scope.include_contacts).bind(requested_at).fetch_one(&mut *tx).await?;
    let reply = json!({"id":id,"lot_id":lot_id,"warehouse_ids":scope.warehouse_ids,
        "include_cost":scope.include_cost,"include_contacts":scope.include_contacts,"status":"queued",
        "requested_at":requested_at,"expires_at":expires_at});
    cmd.finish(&mut tx, member, action, id, 202, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

#[derive(FromRow)]
pub struct Export {
    #[sqlx(flatten)]
    pub scope: Scope,
    pub id: Uuid,
    pub requested_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub expired: bool,
    pub status: String,
    pub contact_cases: Option<Vec<Uuid>>,
    pub lease_id: Option<Uuid>,
    pub snapshot_at: Option<DateTime<Utc>>,
    pub generated_at: Option<DateTime<Utc>>,
    pub row_count: Option<i64>,
    pub byte_count: Option<i64>,
    pub sha256: Option<Vec<u8>>,
    pub object_etag: Option<String>,
    pub error_code: Option<String>,
}

impl Export {
    pub async fn read(db: &mut PgConnection, org: Uuid, member: Uuid, id: Uuid) -> Result<Self> {
        let job:Self = sqlx::query_as(
            "SELECT *,expires_at<=clock_timestamp() AS expired FROM trace_export WHERE org_id=$1 AND member_id=$2 AND id=$3",
        ).bind(org).bind(member).bind(id).fetch_optional(&mut *db).await?.ok_or(Error::Hidden)?;
        let active = job.scope.contact_cases(db).await?.ok_or(Error::Denied)?;
        if let Some(required) = &job.contact_cases
            && !required.iter().all(|id| active.contains(id))
        {
            return Err(Error::Denied);
        }
        Ok(job)
    }
}
