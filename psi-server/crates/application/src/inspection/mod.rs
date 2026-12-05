mod post;
use crate::command::{Command, Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub source_stock_line_id: Uuid,
    pub inspected_at: Option<DateTime<Utc>>,
    pub result: String,
    pub qualified_qty: String,
    pub quarantined_qty: String,
    pub measured_temp: Option<String>,
    pub temperature_unit: Option<String>,
    pub evidence_ref: Option<String>,
}
impl Create {
    fn validate(&self, scale: i16) -> Result<()> {
        if self.inspected_at.is_some_and(|time| time > Utc::now()) {
            return Err(Error::InspectionTimeInFuture);
        }
        let positive =
            |qty: &str| psi_domain::positive_or_zero(qty, scale as u32).map_err(|_| Error::Invalid);
        let a = positive(&self.qualified_qty)?;
        let b = positive(&self.quarantined_qty)?;
        if !(a || b)
            || self.result.trim().is_empty()
            || self
                .evidence_ref
                .as_ref()
                .is_some_and(|r| r.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        match (&self.measured_temp, &self.temperature_unit) {
            (None, None) => Ok(()),
            (Some(t), Some(unit)) if !unit.trim().is_empty() => {
                let abs = t.strip_prefix('-').unwrap_or(t);
                let (whole, frac) = abs.split_once('.').unwrap_or((abs, ""));
                if whole.is_empty()
                    || whole.len() > 4
                    || frac.len() > 2
                    || abs.ends_with('.')
                    || !whole
                        .bytes()
                        .chain(frac.bytes())
                        .all(|b| b.is_ascii_digit())
                {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }
}
#[derive(sqlx::FromRow)]
struct Source {
    warehouse_id: Uuid,
    sku_id: Uuid,
    lot_id: Uuid,
    qty_scale: i16,
}
// The next statement after this row lock sees all inspections committed by previous holders.
async fn source(db: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Source> {
    sqlx::query_as("SELECT l.warehouse_id,l.sku_id,l.lot_id,s.qty_scale FROM stock_doc_line l
        JOIN stock_doc d ON (d.org_id,d.id)=(l.org_id,l.doc_id) JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id)
        WHERE l.org_id=$1 AND l.id=$2 AND d.status='posted' AND d.kind IN ('receipt','sales_return','count_adjust','transfer_receive','transfer_back')
        AND EXISTS(SELECT FROM stock_entry e WHERE e.org_id=l.org_id AND e.doc_line_id=l.id AND e.quality='pending' AND e.delta_qty>0)
        FOR UPDATE OF l FOR SHARE OF s").bind(org).bind(id).fetch_optional(db).await?.ok_or(Error::Hidden)
}
pub async fn create(pool: &PgPool, cmd: Command<'_>, input: Create) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_inspector").await?;
    let s = source(&mut tx, cmd.org, input.source_stock_line_id).await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![s.warehouse_id], true)
        .await?;
    let id = Uuid::now_v7();
    let hash = Sha256::digest(serde_json::to_vec(&input).expect("inspection serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "inspection.create", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    input.validate(s.qty_scale)?;
    sqlx::query("INSERT INTO inspection(org_id,id,source_stock_line_id,sku_id,lot_id,inspector_id,inspected_at,result,
        qualified_qty,quarantined_qty,measured_temp,temperature_unit,evidence_ref)
        VALUES($1,$2,$3,$4,$5,$6,coalesce($7,clock_timestamp()),$8,$9::text::qty,$10::text::qty,$11::text::numeric,$12,$13)")
        .bind(cmd.org).bind(id).bind(input.source_stock_line_id).bind(s.sku_id).bind(s.lot_id).bind(member)
        .bind(input.inspected_at).bind(input.result).bind(input.qualified_qty).bind(input.quarantined_qty)
        .bind(input.measured_temp).bind(input.temperature_unit).bind(input.evidence_ref).execute(&mut *tx).await?;
    let reply = json!({"id":id,"status":"draft","version":1});
    cmd.finish(&mut tx, member, "inspection.create", id, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
#[derive(sqlx::FromRow)]
struct Inspection {
    source_stock_line_id: Uuid,
    inspector_id: Uuid,
    status: String,
    version: i64,
    qualified: bool,
    reviewed_version: Option<i64>,
    reviewed_dates_at: Option<DateTime<Utc>>,
    evidence: bool,
}
#[derive(sqlx::FromRow)]
struct Release {
    expiry_required: bool,
    verified_at: Option<DateTime<Utc>>,
    can_release: bool,
}
#[derive(Copy, Clone)]
pub enum Action {
    Approve,
    Post,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Approve => "inspection.approve",
            Self::Post => "inspection.post",
        }
    }
}
pub async fn transition(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    version: i64,
    action: Action,
) -> Result<Value> {
    if version <= 0 {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let role = match action {
        Action::Approve => "quality_supervisor",
        Action::Post => "quality_inspector",
    };
    let member = cmd.require_role(&mut tx, role).await?;
    let i:Inspection=sqlx::query_as("SELECT source_stock_line_id,inspector_id,status,version,qualified_qty>0 AS qualified,
        reviewed_version,reviewed_dates_at,nullif(btrim(evidence_ref),'') IS NOT NULL AS evidence FROM inspection WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let s = source(&mut tx, cmd.org, i.source_stock_line_id).await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![s.warehouse_id], true)
        .await?;
    let hash = Sha256::digest(format!("{id}:{version}"));
    if let Some(reply) = cmd.claim(&mut tx, member, action.name(), id, &hash).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    if i.version != version {
        return Err(Error::Version);
    }
    if i.status != "draft" {
        return Err(Error::State);
    }
    let release:Release=sqlx::query_as("SELECT s.expiry_required,l.verified_at,w.kind<>'quarantine' AND l.recall_status='clear'
        AND (NOT s.expiry_required OR (l.verified_at IS NOT NULL AND
            l.expires_on-(clock_timestamp() AT TIME ZONE w.timezone)::date>=s.min_receipt_days)) AS can_release
        FROM lot l JOIN sku s ON (s.org_id,s.id)=(l.org_id,l.sku_id) JOIN warehouse w ON w.org_id=l.org_id
        WHERE l.org_id=$1 AND l.id=$2 AND w.id=$3 FOR UPDATE OF l").bind(cmd.org).bind(s.lot_id).bind(s.warehouse_id).fetch_one(&mut *tx).await?;
    if i.qualified && !release.can_release {
        return Err(Error::State);
    }
    let high_risk = i.qualified && release.expiry_required;
    let reply = match action {
        Action::Approve => {
            if member == i.inspector_id {
                return Err(Error::Denied);
            }
            if !high_risk
                || !i.evidence
                || (i.reviewed_version == Some(version)
                    && i.reviewed_dates_at == release.verified_at)
            {
                return Err(Error::State);
            }
            sqlx::query("UPDATE inspection SET reviewed_by=$3,reviewed_at=clock_timestamp(),reviewed_version=version+1,
                reviewed_dates_at=$4,version=version+1 WHERE org_id=$1 AND id=$2").bind(cmd.org).bind(id).bind(member)
                .bind(release.verified_at).execute(&mut *tx).await?;
            json!({"id":id,"status":"draft","version":version+1,"reviewed_version":version+1})
        }
        Action::Post => {
            if high_risk
                && (i.reviewed_version != Some(version)
                    || i.reviewed_dates_at != release.verified_at)
            {
                return Err(Error::State);
            }
            post::apply(&mut tx, cmd.org, id, member, &s, &i, high_risk).await?
        }
    };
    cmd.finish(&mut tx, member, action.name(), id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}

#[derive(Serialize, Deserialize)]
pub struct Edit {
    pub expected_version: i64,
    #[serde(flatten)]
    pub conclusion: Create,
}

pub async fn edit(pool: &PgPool, cmd: Command<'_>, id: Uuid, input: Edit) -> Result<Value> {
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, "quality_inspector").await?;
    let (original,inspector,status,version):(Uuid,Uuid,String,i64)=sqlx::query_as(
        "SELECT source_stock_line_id,inspector_id,status,version FROM inspection WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(cmd.org).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let s = source(&mut tx, cmd.org, original).await?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![s.warehouse_id], true)
        .await?;
    if member != inspector {
        return Err(Error::Denied);
    }
    let hash = Sha256::digest(serde_json::to_vec(&(id, &input)).expect("inspection serialization"));
    if let Some(reply) = cmd
        .claim(&mut tx, member, "inspection.edit", id, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if input.expected_version != version {
        return Err(Error::Version);
    }
    if status != "draft" {
        return Err(Error::State);
    }
    let data = input.conclusion;
    if original != data.source_stock_line_id {
        return Err(Error::Invalid);
    }
    data.validate(s.qty_scale)?;
    sqlx::query("UPDATE inspection SET inspected_at=coalesce($3,inspected_at),result=$4,qualified_qty=$5::text::qty,quarantined_qty=$6::text::qty,
        measured_temp=$7::text::numeric,temperature_unit=$8,evidence_ref=$9,version=version+1,reviewed_by=NULL,
        reviewed_version=NULL,reviewed_at=NULL,reviewed_dates_at=NULL WHERE org_id=$1 AND id=$2")
        .bind(cmd.org).bind(id).bind(data.inspected_at).bind(data.result).bind(data.qualified_qty).bind(data.quarantined_qty)
        .bind(data.measured_temp).bind(data.temperature_unit).bind(data.evidence_ref).execute(&mut *tx).await?;
    let reply = json!({"id":id,"status":"draft","version":version+1});
    cmd.finish(&mut tx, member, "inspection.edit", id, 200, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
