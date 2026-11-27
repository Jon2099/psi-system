use super::lock_lots;
use crate::command::{Command, Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const QUALITY: &[&str] = &["quality_inspector", "quality_supervisor"];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    pub expected_version: i64,
    pub notified_at: DateTime<Utc>,
    pub evidence_ref: String,
    pub outstanding_reason: Option<String>,
}
#[derive(Copy, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Close,
    Release,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Release => "release",
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestReview {
    pub expected_version: i64,
    pub kind: Kind,
    pub lot_id: Option<Uuid>,
    pub reason: String,
    pub evidence_ref: String,
}
#[derive(Copy, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Approve,
    Reject,
    Withdraw,
}
impl Outcome {
    fn status(self) -> &'static str {
        match self {
            Self::Approve => "approved",
            Self::Reject => "rejected",
            Self::Withdraw => "withdrawn",
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub expected_version: i64,
    pub decision: Outcome,
    pub reason: Option<String>,
}

fn hash(input: impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(&input).expect("recall command serialization")).to_vec()
}

#[derive(sqlx::FromRow)]
struct Case {
    status: String,
    version: i64,
}
impl Case {
    async fn lock(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Self> {
        sqlx::query_as(
            "SELECT status,version FROM recall_case WHERE org_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(org)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Hidden)
    }
    fn check(&self, expected: i64) -> Result<()> {
        if self.version != expected {
            return Err(Error::Version);
        }
        Ok(())
    }
}
async fn bump(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "UPDATE recall_case SET version=version+1 WHERE org_id=$1 AND id=$2 RETURNING version",
    )
    .bind(org)
    .bind(id)
    .fetch_one(db)
    .await?)
}

pub async fn notify(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    line: Uuid,
    input: Notice,
) -> Result<Value> {
    if input.expected_version < 1
        || input.evidence_ref.trim().is_empty()
        || input.notified_at > Utc::now()
        || input
            .outstanding_reason
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_any_role(&mut tx, QUALITY).await?;
    let case = Case::lock(&mut tx, cmd.org, id).await?;
    let (lot,wh):(Uuid,Uuid)=sqlx::query_as("SELECT l.lot_id,l.warehouse_id FROM recall_exposure e
        JOIN stock_doc_line l ON (l.org_id,l.id)=(e.org_id,e.shipment_line_id)
        JOIN warehouse_grant g ON (g.org_id,g.warehouse_id)=(l.org_id,l.warehouse_id)
        WHERE e.org_id=$1 AND e.case_id=$2 AND e.shipment_line_id=$3 AND g.member_id=$4 FOR UPDATE OF l FOR SHARE OF g")
        .bind(cmd.org).bind(id).bind(line).bind(member).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    lock_lots(&mut tx, cmd.org, member, &[lot]).await?;
    let action = "recall.notify";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &hash((id, line, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    case.check(input.expected_version)?;
    if case.status != "active" {
        return Err(Error::State);
    }
    let reviewed:String=sqlx::query_scalar("INSERT INTO recall_contact(org_id,id,case_id,lot_id,sku_id,shipment_line_id,customer_id,
        notified_at,disposition,evidence_ref,outstanding_reason,reviewed_outstanding)
        SELECT s.org_id,$4,s.case_id,s.lot_id,l.sku_id,s.id,s.partner_id,$5,'notified',$6,$7,s.outstanding_qty
        FROM recall_case_shipment s JOIN lot l ON (l.org_id,l.id)=(s.org_id,s.lot_id)
        WHERE s.org_id=$1 AND s.case_id=$2 AND s.id=$3
        ON CONFLICT(org_id,case_id,shipment_line_id) DO UPDATE SET notified_at=excluded.notified_at,disposition='notified',
            evidence_ref=excluded.evidence_ref,outstanding_reason=excluded.outstanding_reason,reviewed_outstanding=excluded.reviewed_outstanding
        RETURNING reviewed_outstanding::text")
        .bind(cmd.org).bind(id).bind(line).bind(Uuid::now_v7()).bind(input.notified_at).bind(&input.evidence_ref).bind(&input.outstanding_reason)
        .fetch_optional(&mut *tx).await?.ok_or(Error::State)?;
    let version = bump(&mut tx, cmd.org, id).await?;
    let reply = json!({"id":id,"shipment_line_id":line,"warehouse_id":wh,"notified_at":input.notified_at,"evidence_ref":input.evidence_ref,
        "outstanding_reason":input.outstanding_reason,"reviewed_outstanding":reviewed,"version":version});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

struct Scope {
    lots: Vec<Uuid>,
    warehouses: Vec<Uuid>,
}
impl Scope {
    async fn authorize(
        db: &mut PgConnection,
        cmd: &Command<'_>,
        case: Uuid,
        member: Uuid,
        lot: Option<Uuid>,
    ) -> Result<Self> {
        let lots:Vec<Uuid>=sqlx::query_scalar("SELECT lot_id FROM recall_lot WHERE org_id=$1 AND case_id=$2 AND ($3::uuid IS NULL OR lot_id=$3) ORDER BY lot_id")
            .bind(cmd.org).bind(case).bind(lot).fetch_all(&mut *db).await?;
        if lots.is_empty() {
            return Err(Error::Hidden);
        }
        lock_lots(db, cmd.org, member, &lots).await?;
        let mut warehouses=sqlx::query_scalar("SELECT DISTINCT warehouse_id FROM lot_business_warehouse WHERE org_id=$1 AND lot_id=ANY($2) ORDER BY warehouse_id")
            .bind(cmd.org).bind(&lots).fetch_all(&mut *db).await?;
        cmd.authorize_warehouses(db, member, &mut warehouses, false)
            .await
            .map_err(Error::hide_denied)?;
        Ok(Self { lots, warehouses })
    }
    async fn snapshot(
        &self,
        db: &mut PgConnection,
        org: Uuid,
        id: Uuid,
        kind: &str,
    ) -> Result<Value> {
        let (ready, snapshot): (bool, Value) = sqlx::query_as(include_str!("snapshot.sql"))
            .bind(org)
            .bind(id)
            .bind(&self.lots)
            .fetch_one(db)
            .await?;
        if kind == "close" && !ready {
            return Err(Error::RecallIncomplete);
        }
        Ok(snapshot)
    }
}

pub async fn request_review(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    input: RequestReview,
) -> Result<Value> {
    if input.expected_version < 1
        || input.reason.trim().is_empty()
        || input.evidence_ref.trim().is_empty()
        || (input.kind == Kind::Release) != input.lot_id.is_some()
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_any_role(&mut tx, QUALITY).await?;
    let case = Case::lock(&mut tx, cmd.org, id).await?;
    let scope = Scope::authorize(&mut tx, &cmd, id, member, input.lot_id).await?;
    let action = "recall.request_review";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &hash((id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    case.check(input.expected_version)?;
    if case.status == "draft" || (input.kind == Kind::Close && case.status != "active") {
        return Err(Error::State);
    }
    if let Some(lot) = input.lot_id {
        let released:bool=sqlx::query_scalar("SELECT released_at IS NOT NULL FROM recall_lot WHERE org_id=$1 AND case_id=$2 AND lot_id=$3")
            .bind(cmd.org).bind(id).bind(lot).fetch_one(&mut *tx).await?;
        if released {
            return Err(Error::State);
        }
    }
    let snapshot = scope
        .snapshot(&mut tx, cmd.org, id, input.kind.name())
        .await?;
    let review = Uuid::now_v7();
    let insert=sqlx::query("INSERT INTO recall_review(org_id,id,case_id,kind,lot_id,reason,evidence_ref,warehouse_ids,snapshot,requested_by)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT DO NOTHING")
        .bind(cmd.org).bind(review).bind(id).bind(input.kind.name()).bind(input.lot_id).bind(&input.reason).bind(&input.evidence_ref)
        .bind(&scope.warehouses).bind(&snapshot).bind(member).execute(&mut *tx).await?;
    if insert.rows_affected() != 1 {
        return Err(Error::State);
    }
    let reply = json!({"id":id,"review_id":review,"kind":input.kind,"lot_id":input.lot_id,"review_status":"pending",
        "version":bump(&mut tx,cmd.org,id).await?});
    cmd.finish(&mut tx, member, action, id, 201, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}

#[derive(sqlx::FromRow)]
struct Review {
    kind: String,
    lot_id: Option<Uuid>,
    status: String,
    requested_by: Uuid,
    snapshot: Value,
    warehouse_ids: Vec<Uuid>,
}
pub async fn decide(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    review_id: Uuid,
    input: Decision,
) -> Result<Value> {
    if input.expected_version < 1
        || (input.decision != Outcome::Approve
            && input.reason.as_deref().unwrap_or("").trim().is_empty())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let roles = if input.decision == Outcome::Withdraw {
        QUALITY
    } else {
        &["quality_supervisor"]
    };
    let member = cmd.require_any_role(&mut tx, roles).await?;
    let case = Case::lock(&mut tx, cmd.org, id).await?;
    let mut review: Review = sqlx::query_as(
        "SELECT kind,lot_id,status,requested_by,snapshot,warehouse_ids FROM recall_review
         WHERE org_id=$1 AND case_id=$2 AND id=$3 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(id)
    .bind(review_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Hidden)?;
    let scope = Scope::authorize(&mut tx, &cmd, id, member, review.lot_id).await?;
    cmd.authorize_warehouses(&mut tx, member, &mut review.warehouse_ids, false)
        .await
        .map_err(Error::hide_denied)?;
    if (input.decision == Outcome::Withdraw) != (member == review.requested_by) {
        return Err(Error::Denied);
    }
    let action = "recall.decide_review";
    if let Some(reply) = cmd
        .claim(&mut tx, member, action, id, &hash((id, review_id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    case.check(input.expected_version)?;
    if review.status != "pending" {
        return Err(Error::State);
    }
    if input.decision == Outcome::Approve {
        let current = scope.snapshot(&mut tx, cmd.org, id, &review.kind).await?;
        if current != review.snapshot || scope.warehouses != review.warehouse_ids {
            return Err(Error::RecallEvidenceChanged);
        }
        if let Some(lot) = review.lot_id {
            let change = sqlx::query(
                "UPDATE recall_lot SET released_at=clock_timestamp(),released_by=$4
                WHERE org_id=$1 AND case_id=$2 AND lot_id=$3 AND released_at IS NULL",
            )
            .bind(cmd.org)
            .bind(id)
            .bind(lot)
            .bind(member)
            .execute(&mut *tx)
            .await?;
            if change.rows_affected() != 1 {
                return Err(Error::State);
            }
            sqlx::query("UPDATE lot SET recall_status='clear',version=version+1 WHERE org_id=$1 AND id=$2 AND recall_status='blocked' AND NOT EXISTS(
                SELECT FROM recall_lot r JOIN recall_case c ON (c.org_id,c.id)=(r.org_id,r.case_id)
                WHERE r.org_id=$1 AND r.lot_id=$2 AND c.status IN ('active','closed') AND r.released_at IS NULL)")
                .bind(cmd.org).bind(lot).execute(&mut *tx).await?;
        } else {
            if case.status != "active" {
                return Err(Error::State);
            }
            sqlx::query("UPDATE recall_case SET status='closed',closed_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
                .bind(cmd.org).bind(id).execute(&mut *tx).await?;
        }
    }
    sqlx::query("UPDATE recall_review SET decided_by=$3,decided_at=clock_timestamp(),decision_reason=$4,status=$5 WHERE org_id=$1 AND id=$2")
        .bind(cmd.org).bind(review_id).bind(member).bind(&input.reason).bind(input.decision.status()).execute(&mut *tx).await?;
    let reply = json!({"id":id,"review_id":review_id,"kind":review.kind,"lot_id":review.lot_id,"review_status":input.decision.status(),
        "version":bump(&mut tx,cmd.org,id).await?});
    cmd.finish(&mut tx, member, action, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
