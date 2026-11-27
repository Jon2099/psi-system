use super::{Posting, digest, movement, routes, valid_quantity};
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Receive,
    SendBack,
    Loss,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Receive => "receive",
            Self::SendBack => "send_back",
            Self::Loss => "loss",
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settlement {
    pub dispatch_line_id: Uuid,
    pub expected_version: i64,
    pub base_qty: String,
    pub business_date: NaiveDate,
    pub reason: Option<String>,
    pub evidence_ref: Option<String>,
    pub responsible_member_id: Option<Uuid>,
}
pub async fn settle(
    pool: &PgPool,
    cmd: Command<'_>,
    dispatch: Uuid,
    action: Action,
    i: Settlement,
) -> Result<Value> {
    if i.expected_version < 1
        || ((action == Action::Loss || action == Action::SendBack)
            && i.reason.as_deref().unwrap_or("").trim().is_empty())
        || (action == Action::Loss
            && (i.evidence_ref.as_deref().unwrap_or("").trim().is_empty()
                || i.responsible_member_id.is_none()))
        || (action != Action::Loss && i.responsible_member_id.is_some())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_role(&mut tx, "warehouse_operator").await?;
    let r = routes(&mut tx, org, dispatch, Some(i.dispatch_line_id))
        .await?
        .pop()
        .ok_or(Error::Hidden)?;
    let wh = if action == Action::SendBack {
        r.source
    } else {
        r.destination
    };
    cmd.authorize_warehouses(&mut tx, member, &mut vec![wh], false)
        .await
        .map_err(Error::hide_denied)?;
    let verb = format!("transfer.{}", action.name());
    if let Some(reply) = cmd
        .claim(&mut tx, member, &verb, dispatch, &digest((dispatch, &i)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if r.version != i.expected_version {
        return Err(Error::Version);
    }
    let source = r.transit_bucket.ok_or(Error::State)?;
    valid_quantity(&i.base_qty, r.scale, &r.mode)?;
    cmd.authorize_warehouses(&mut tx, member, &mut vec![wh], true)
        .await?;
    let live:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM reversal_source WHERE org_id=$1 AND original_line_id=$2 AND effective_posting_id IS NOT NULL)")
        .bind(org).bind(r.line).fetch_one(&mut *tx).await?;
    if !live {
        return Err(Error::State);
    }
    sqlx::query("SELECT id FROM lot WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(org)
        .bind(r.lot)
        .fetch_one(&mut *tx)
        .await?;
    let doc = Uuid::now_v7();
    let line = Uuid::now_v7();
    let kind = match action {
        Action::Loss => "loss",
        Action::Receive => "transfer_receive",
        Action::SendBack => "transfer_back",
    };
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by,reason,evidence_ref)
        VALUES($1,$2,$3,$4,'draft',$5,$6,$7,$8)").bind(org).bind(doc).bind(format!("TF-{doc}")).bind(kind).bind(i.business_date)
        .bind(member).bind(&i.reason).bind(&i.evidence_ref).execute(&mut *tx).await?;
    if let Some(person) = i.responsible_member_id {
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM member WHERE org_id=$1 AND id=$2 AND enabled)",
        )
        .bind(org)
        .bind(person)
        .fetch_one(&mut *tx)
        .await?;
        if !known {
            return Err(Error::Invalid);
        }
    }
    sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,base_per_unit,sku_description,tracking_mode,
        reason,evidence_ref,responsible_member_id,loss_reason_code,loss_bucket_id)
        SELECT $1,$2,$3,1,$4,id,$6,$7::text::qty,base_unit,$7::text::qty,1,concat_ws(' ',name,specification),tracking_mode,$8,$9,$10,
        CASE WHEN $11::uuid IS NOT NULL THEN 'transit_shortage' END,$11 FROM sku WHERE org_id=$1 AND id=$5")
        .bind(org).bind(line).bind(doc).bind(if action==Action::Loss{r.transit}else{wh}).bind(r.sku).bind(r.lot).bind(&i.base_qty)
        .bind(&i.reason).bind(&i.evidence_ref).bind(i.responsible_member_id).bind((action==Action::Loss).then_some(source)).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO transfer_leg(org_id,doc_line_id,dispatch_line_id,sku_id,lot_id,action) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(org).bind(line).bind(r.line).bind(r.sku).bind(r.lot).bind(action.name()).execute(&mut *tx).await?;
    let mut reply = json!({"id":doc,"kind":kind,"dispatch_id":dispatch,"dispatch_line_id":r.line,"doc_line_id":line,"line_version":r.version,"version":1,"status":"draft"});
    if action == Action::Loss {
        let fits: bool = sqlx::query_scalar(
            "SELECT on_hand>=$3::text::qty FROM stock_balance WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(source)
        .bind(&i.base_qty)
        .fetch_one(&mut *tx)
        .await?;
        if !fits {
            return Err(Error::Insufficient);
        }
    } else {
        let mut scopes = [r.transit, wh];
        scopes.sort();
        for warehouse in scopes {
            crate::stock::lock_scope(&mut tx, org, warehouse, r.sku).await?;
        }
        let p = Posting::start(&mut tx, org, doc, member).await?;
        let quality:String=sqlx::query_scalar("SELECT CASE WHEN w.kind='quarantine' OR l.recall_status='blocked' THEN 'quarantined'
            WHEN b.quality='qualified' AND s.expiry_required AND (l.verified_at IS NULL OR l.expires_on IS NULL OR l.expires_on-($5::timestamptz AT TIME ZONE w.timezone)::date<s.min_receipt_days) THEN 'pending'
            ELSE b.quality END FROM stock_balance b JOIN lot l ON (l.org_id,l.id)=(b.org_id,b.lot_id) JOIN sku s ON (s.org_id,s.id)=(b.org_id,b.sku_id)
            JOIN warehouse w ON w.org_id=b.org_id AND w.id=$4 WHERE b.org_id=$1 AND b.id=$2 AND b.warehouse_id=$3 FOR SHARE OF s,w")
            .bind(org).bind(source).bind(r.transit).bind(wh).bind(p.time).fetch_one(&mut *tx).await?;
        if quality == "qualified" {
            sqlx::query("UPDATE lot l SET date_locked_at=$3,version=l.version+1 FROM sku s WHERE (s.org_id,s.id)=(l.org_id,l.sku_id)
                AND l.org_id=$1 AND l.id=$2 AND l.date_locked_at IS NULL AND s.expiry_required").bind(org).bind(r.lot).bind(p.time).execute(&mut *tx).await?;
        }
        let target = r.bucket(&mut tx, org, wh, &quality).await?;
        let cost =
            movement::consume(&mut tx, org, r.line, source, &i.base_qty, action.name()).await?;
        p.move_into(&mut tx, line, source, target, &i.base_qty, cost)
            .await?;
        p.seal(&mut tx).await?;
        reply["posting_id"] = json!(p.id);
        reply["status"] = json!("posted");
        reply["version"] = json!(2);
        reply["line_version"] = json!(r.version + 1);
        reply["quality"] = json!(quality);
    }
    cmd.finish(&mut tx, member, &verb, dispatch, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
