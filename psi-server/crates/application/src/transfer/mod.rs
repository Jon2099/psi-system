mod draft;
mod movement;
mod settle;
pub use draft::{Create, Decision, DraftAction, change, create};
pub(crate) use movement::consume;
pub use settle::{Action, Settlement, settle};

use crate::command::{Error, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

fn digest(v: impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(&v).expect("transfer command serialization")).to_vec()
}

#[derive(sqlx::FromRow)]
pub(crate) struct Route {
    line: Uuid,
    source: Uuid,
    destination: Uuid,
    transit: Uuid,
    sku: Uuid,
    lot: Uuid,
    mode: String,
    scale: i16,
    qty: String,
    version: i64,
    planned_bucket: Option<Uuid>,
    transit_bucket: Option<Uuid>,
    quality: String,
}
async fn routes(
    db: &mut PgConnection,
    org: Uuid,
    doc: Uuid,
    line: Option<Uuid>,
) -> Result<Vec<Route>> {
    Ok(sqlx::query_as("SELECT l.id AS line,t.source_warehouse_id AS source,t.destination_warehouse_id AS destination,
        t.transit_warehouse_id AS transit,t.sku_id AS sku,t.lot_id AS lot,l.tracking_mode AS mode,k.qty_scale AS scale,
        t.dispatched::text AS qty,t.version,t.planned_bucket_id AS planned_bucket,e.bucket_id AS transit_bucket,
        coalesce(b.quality,e.quality,'') AS quality
        FROM stock_doc_line l JOIN transfer_line t ON (t.org_id,t.dispatch_line_id)=(l.org_id,l.id)
        JOIN sku k ON (k.org_id,k.id)=(t.org_id,t.sku_id)
        LEFT JOIN stock_balance b ON (b.org_id,b.id)=(t.org_id,t.planned_bucket_id)
        LEFT JOIN stock_entry e ON (e.org_id,e.doc_line_id)=(t.org_id,t.dispatch_line_id) AND e.leg_no=2
        WHERE l.org_id=$1 AND l.doc_id=$2 AND ($3::uuid IS NULL OR l.id=$3) ORDER BY l.id FOR UPDATE OF t")
        .bind(org).bind(doc).bind(line).fetch_all(db).await?)
}
fn valid_quantity(qty: &str, scale: i16, mode: &str) -> Result<()> {
    if psi_domain::positive_or_zero(qty, scale as u32) != Ok(true)
        || (mode == "serial" && qty.trim_start_matches('0') != "1")
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
struct Posting {
    org: Uuid,
    doc: Uuid,
    id: Uuid,
    time: DateTime<Utc>,
}
impl Posting {
    async fn start(db: &mut PgConnection, org: Uuid, doc: Uuid, member: Uuid) -> Result<Self> {
        let id = Uuid::now_v7();
        let time=sqlx::query_scalar("INSERT INTO posting(org_id,id,doc_id,posted_by,posted_at) VALUES($1,$2,$3,$4,clock_timestamp()) RETURNING posted_at")
            .bind(org).bind(id).bind(doc).bind(member).fetch_one(db).await?;
        Ok(Self { org, doc, id, time })
    }
    async fn seal(&self, db: &mut PgConnection) -> Result<()> {
        sqlx::query(
            "UPDATE stock_doc SET status='posted',version=version+1 WHERE org_id=$1 AND id=$2",
        )
        .bind(self.org)
        .bind(self.doc)
        .execute(&mut *db)
        .await?;
        sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
            .bind(self.org)
            .bind(self.id)
            .execute(db)
            .await?;
        Ok(())
    }
}

pub async fn archive_next(pool: &sqlx::PgPool) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let candidate: Option<(Uuid, Uuid)> = sqlx::query_as(include_str!("archive.sql"))
        .fetch_optional(&mut *tx)
        .await?;
    if let Some((org, warehouse)) = candidate {
        sqlx::query("UPDATE warehouse SET enabled=false,archived_at=clock_timestamp() WHERE org_id=$1 AND id=$2 AND enabled AND system_managed")
            .bind(org).bind(warehouse).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(candidate.is_some())
}
