use super::{Head, digest, head, post, warehouses};
use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Submit,
    Approve,
    Reject,
    WithdrawApproval,
    Cancel,
    Post,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::WithdrawApproval => "withdraw_approval",
            Self::Cancel => "cancel",
            Self::Post => "post",
        }
    }
    fn next(self, status: &str) -> Result<&'static str> {
        match (self, status) {
            (Self::Submit, "draft") => Ok("submitted"),
            (Self::Approve, "submitted") => Ok("approved"),
            (Self::Reject, "submitted") => Ok("draft"),
            (Self::WithdrawApproval, "approved" | "submitted") => Ok("draft"),
            (Self::Cancel, "draft" | "approved" | "submitted") => Ok("cancelled"),
            (Self::Post, "approved") => Ok("posted"),
            _ => Err(Error::State),
        }
    }
    fn roles(self) -> &'static [&'static str] {
        match self {
            Self::Approve | Self::Reject => &["warehouse_supervisor"],
            Self::WithdrawApproval => &["warehouse_supervisor", "warehouse_operator"],
            _ => &["warehouse_operator"],
        }
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub expected_version: i64,
    pub reason: Option<String>,
}

async fn verify_review(
    db: &mut PgConnection,
    org: Uuid,
    doc: Uuid,
    h: &Head,
    action: Action,
) -> Result<()> {
    if action == Action::Submit {
        let ready:bool=sqlx::query_scalar("SELECT coalesce(bool_and(loss_bucket_id IS NOT NULL AND loss_reason_code IS NOT NULL AND responsible_member_id IS NOT NULL
            AND nullif(btrim(reason),'') IS NOT NULL AND nullif(btrim(evidence_ref),'') IS NOT NULL),false) FROM stock_doc_line WHERE org_id=$1 AND doc_id=$2")
            .bind(org).bind(doc).fetch_one(db).await?;
        if !ready {
            return Err(Error::Invalid);
        }
    } else if matches!(action, Action::Approve | Action::Post) {
        let previous = if action == Action::Approve {
            "submit"
        } else {
            "approve"
        };
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_doc_approval_history WHERE org_id=$1 AND doc_id=$2 AND doc_version=$3
            AND action=$4 AND reviewed_content=loss_review_content($1,$2))").bind(org).bind(doc).bind(h.version).bind(previous).fetch_one(db).await?;
        if !current {
            return Err(Error::State);
        }
    }
    Ok(())
}
pub async fn transition(
    pool: &PgPool,
    cmd: Command<'_>,
    doc: Uuid,
    action: Action,
    input: Decision,
) -> Result<Value> {
    if input.expected_version < 1
        || (matches!(
            action,
            Action::Reject | Action::WithdrawApproval | Action::Cancel
        ) && input.reason.as_deref().unwrap_or("").trim().is_empty())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let org = cmd.org;
    let member = cmd.require_any_role(&mut tx, action.roles()).await?;
    let h = head(&mut tx, org, doc).await?;
    let mut wh = warehouses(&mut tx, org, doc).await?;
    cmd.authorize_warehouses(&mut tx, member, &mut wh, false)
        .await
        .map_err(Error::hide_denied)?;
    let verb = format!("loss.{}", action.name());
    if let Some(reply) = cmd
        .claim(&mut tx, member, &verb, doc, &digest(&(doc, action, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    let next = action.next(&h.status)?;
    if matches!(action, Action::Approve | Action::Reject)
        && (h.created_by == member || h.last_edited_by == Some(member))
    {
        return Err(Error::Denied);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut wh, true)
        .await?;
    verify_review(&mut tx, org, doc, &h, action).await?;
    let mut reply = json!({"id":doc,"status":next,"version":h.version+1});
    if action == Action::Post {
        reply["posting_id"] = json!(post::apply(&mut tx, org, member, doc, h.business_date).await?);
    } else {
        sqlx::query("UPDATE stock_doc SET status=$3,version=version+1,approved_by=$4 WHERE org_id=$1 AND id=$2")
            .bind(org).bind(doc).bind(next).bind((action==Action::Approve).then_some(member)).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO stock_doc_approval_history(org_id,id,doc_id,doc_version,action,from_status,to_status,actor_id,occurred_at,reason,reviewed_content)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp(),$9,loss_review_content($1,$3))")
            .bind(org).bind(Uuid::now_v7()).bind(doc).bind(h.version+1).bind(action.name()).bind(&h.status).bind(next).bind(member).bind(&input.reason).execute(&mut *tx).await?;
    }
    cmd.finish(&mut tx, member, &verb, doc, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
