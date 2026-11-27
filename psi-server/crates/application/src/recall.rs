mod disposition;
mod review;
use crate::command::{Command, Error, Result};
pub use disposition::{Disposition, dispose};
pub use review::{Decision, Notice, RequestReview, decide, notify, request_review};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub reason: String,
    pub lot_ids: Vec<Uuid>,
}

// All inventory writers lock the physical identities before changing their stock or reservations.
// Each requested lot must have an authorized business warehouse. A block follows the entire lot.
async fn lock_lots(db: &mut PgConnection, org: Uuid, member: Uuid, ids: &[Uuid]) -> Result<()> {
    let lots: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM lot WHERE org_id=$1 AND id=ANY($2) AND tracking_mode='lot' AND EXISTS (
           SELECT FROM lot_business_warehouse w JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id)
           WHERE w.org_id=lot.org_id AND w.lot_id=lot.id AND g.member_id=$3)
         ORDER BY id FOR UPDATE",
    ).bind(org).bind(ids).bind(member).fetch_all(&mut *db).await?;
    if lots != ids {
        return Err(Error::Hidden);
    }
    let authorized:Vec<Uuid>=sqlx::query_scalar("SELECT w.lot_id FROM lot_business_warehouse w
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(w.org_id,w.warehouse_id)
        WHERE w.org_id=$1 AND w.lot_id=ANY($2) AND g.member_id=$3 ORDER BY g.warehouse_id,w.lot_id FOR SHARE OF g")
        .bind(org).bind(ids).bind(member).fetch_all(db).await?;
    if authorized
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != ids.len()
    {
        return Err(Error::Hidden);
    }
    Ok(())
}

pub async fn create(pool: &PgPool, cmd: Command<'_>, mut input: Create) -> Result<Value> {
    input.lot_ids.sort();
    if input.lot_ids.is_empty()
        || input.lot_ids.windows(2).any(|p| p[0] == p[1])
        || input.reason.trim().is_empty()
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_supervisor").await?;
    lock_lots(&mut tx, cmd.org, member, &input.lot_ids).await?;
    let id = Uuid::now_v7();
    let hash = Sha256::digest(serde_json::to_vec(&input).expect("recall serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "recall.create", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    let case_no = format!("RC-{id}");
    sqlx::query("INSERT INTO recall_case(org_id,id,case_no,status,reason,created_by) VALUES($1,$2,$3,'draft',$4,$5)")
        .bind(cmd.org).bind(id).bind(&case_no).bind(&input.reason).bind(member).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO recall_lot(org_id,case_id,lot_id) SELECT $1,$2,id FROM unnest($3::uuid[]) id",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(&input.lot_ids)
    .execute(&mut *tx)
    .await?;
    let reply = json!({"id":id,"case_no":case_no,"status":"draft","version":1,"reason":input.reason,"lot_ids":input.lot_ids});
    cmd.finish(&mut tx, member, "recall.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

pub async fn activate(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    expected_version: i64,
) -> Result<Value> {
    if expected_version < 1 {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_supervisor").await?;
    let (case_no, state, version): (String, String, i64) = sqlx::query_as(
        "SELECT case_no,status,version FROM recall_case WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let lots: Vec<Uuid> = sqlx::query_scalar(
        "SELECT lot_id FROM recall_lot WHERE org_id=$1 AND case_id=$2 ORDER BY lot_id",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if lots.is_empty() {
        return Err(Error::Hidden);
    }
    lock_lots(&mut tx, cmd.org, member, &lots).await?;
    let hash = Sha256::digest(
        serde_json::to_vec(&(id, expected_version)).expect("recall version serialization"),
    );
    if let Some(reply) = cmd
        .claim(&mut tx, member, "recall.activate", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if expected_version != version {
        return Err(Error::Version);
    }
    if state != "draft" {
        return Err(Error::State);
    }
    sqlx::query("UPDATE lot SET recall_status='blocked',version=version+1 WHERE org_id=$1 AND id=ANY($2) AND recall_status='clear'")
        .bind(cmd.org).bind(&lots).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO recall_exposure(org_id,case_id,lot_id,shipment_line_id)
        SELECT org_id,$2,lot_id,id FROM recall_shipment_progress WHERE org_id=$1 AND lot_id=ANY($3)")
        .bind(cmd.org).bind(id).bind(&lots).execute(&mut *tx).await?;
    let holds:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM reservation WHERE org_id=$1 AND lot_id=ANY($2) AND state='active' ORDER BY id FOR UPDATE")
        .bind(cmd.org).bind(&lots).fetch_all(&mut *tx).await?;
    let event_ids: Vec<_> = holds.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query("WITH changed AS (
        UPDATE reservation SET state='pending_realloc',version=version+1 WHERE org_id=$1 AND id=ANY($2)
        RETURNING id,allocated-shipped-released AS remaining)
        INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,actor_ref,reason,occurred_at)
        SELECT $1,v.event_id,c.id,'recall',c.remaining,$4,$5,clock_timestamp() FROM changed c
        JOIN unnest($2::uuid[],$3::uuid[]) v(id,event_id) USING(id)")
        .bind(cmd.org).bind(&holds).bind(&event_ids).bind(member.to_string()).bind(&case_no).execute(&mut *tx).await?;
    let activated: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE recall_case SET status='active',activated_at=clock_timestamp(),version=version+1
        WHERE org_id=$1 AND id=$2 RETURNING activated_at",
    )
    .bind(cmd.org)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let reply = json!({"id":id,"case_no":case_no,"status":"active","version":version+1,"activated_at":activated,"lot_ids":lots});
    cmd.finish(&mut tx, member, "recall.activate", id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
