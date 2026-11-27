use super::{Head, Scope, digest, head, post, scopes};
use crate::{
    command::{Command, Error, Result},
    stock::lock_control,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Freeze,
    Submit,
    Approve,
    Reject,
    Withdraw,
    Post,
    Confirm,
    Cancel,
}
impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Freeze => "freeze",
            Self::Submit => "submit",
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::Withdraw => "withdraw_approval",
            Self::Post => "post",
            Self::Confirm => "confirm",
            Self::Cancel => "cancel",
        }
    }
    fn role(self) -> &'static str {
        match self {
            Self::Approve | Self::Reject | Self::Withdraw | Self::Confirm | Self::Cancel => {
                "warehouse_supervisor"
            }
            _ => "warehouse_operator",
        }
    }
    fn next(self, state: &str) -> Result<&'static str> {
        match (self, state) {
            (Self::Freeze, "draft") => Ok("draft"),
            (Self::Submit, "draft") => Ok("submitted"),
            (Self::Approve, "submitted") => Ok("approved"),
            (Self::Reject, "submitted") | (Self::Withdraw, "submitted" | "approved") => Ok("draft"),
            (Self::Post, "approved") => Ok("posted"),
            (Self::Confirm, "draft") => Ok("completed_no_adjustment"),
            (Self::Cancel, "draft" | "submitted" | "approved") => Ok("cancelled"),
            _ => Err(Error::State),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Estimate {
    pub bucket_id: Uuid,
    pub value_minor: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub expected_version: i64,
    pub reason: Option<String>,
    #[serde(default)]
    pub estimates: Vec<Estimate>,
}

async fn freeze(db: &mut PgConnection, org: Uuid, member: Uuid, target: &[Scope]) -> Result<()> {
    if !target.iter().all(|s| s.state == "draft") {
        return Err(Error::State);
    }
    for s in target {
        crate::stock::require_unfrozen(db, org, s.warehouse_id, s.sku_id).await?;
        sqlx::query("UPDATE count_scope SET state='frozen',version=version+1,frozen_by=$3,frozen_at=clock_timestamp() WHERE org_id=$1 AND id=$2")
            .bind(org).bind(s.id).bind(member).execute(&mut *db).await?;
        sqlx::query("INSERT INTO count_result(org_id,scope_id,bucket_id,warehouse_id,sku_id,lot_id,book_qty)
            SELECT org_id,$2,id,warehouse_id,sku_id,lot_id,on_hand FROM stock_balance WHERE org_id=$1 AND warehouse_id=$3 AND sku_id=$4")
            .bind(org).bind(s.id).bind(s.warehouse_id).bind(s.sku_id).execute(&mut *db).await?;
    }
    Ok(())
}
async fn independent(
    db: &mut PgConnection,
    org: Uuid,
    doc: Uuid,
    member: Uuid,
    h: &Head,
    target: &[Scope],
    action: Action,
) -> Result<()> {
    if h.created_by == member || target.iter().any(|s| s.frozen_by == Some(member)) {
        return Err(Error::Denied);
    }
    if action == Action::Cancel {
        return Ok(());
    }
    let interfered: bool = sqlx::query_scalar("SELECT count_participated($1,$2,$3)")
        .bind(org)
        .bind(doc)
        .bind(member)
        .fetch_one(db)
        .await?;
    if interfered {
        Err(Error::Denied)
    } else {
        Ok(())
    }
}
async fn estimate(
    db: &mut PgConnection,
    org: Uuid,
    doc: Uuid,
    member: Uuid,
    estimates: &[Estimate],
) -> Result<()> {
    let wanted:Vec<Uuid>=sqlx::query_scalar("SELECT r.bucket_id FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id)
        WHERE r.org_id=$1 AND s.count_doc_id=$2 AND r.book_qty=0 AND r.actual_qty>0 ORDER BY r.bucket_id")
        .bind(org).bind(doc).fetch_all(&mut *db).await?;
    let mut got = estimates.iter().map(|e| e.bucket_id).collect::<Vec<_>>();
    got.sort();
    if got != wanted {
        return Err(Error::Invalid);
    }
    if got.is_empty() {
        return Ok(());
    }
    let permitted: bool =
        sqlx::query_scalar("SELECT cost_access FROM member WHERE org_id=$1 AND id=$2")
            .bind(org)
            .bind(member)
            .fetch_one(&mut *db)
            .await?;
    if !permitted {
        return Err(Error::Denied);
    }
    for e in estimates {
        if !e.value_minor.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
        let value = e.value_minor.parse::<i64>().map_err(|_| Error::Invalid)?;
        sqlx::query("UPDATE count_result r SET estimated_value_minor=$4 FROM count_scope s
            WHERE (s.org_id,s.id)=(r.org_id,r.scope_id) AND r.org_id=$1 AND s.count_doc_id=$2 AND r.bucket_id=$3")
            .bind(org).bind(doc).bind(e.bucket_id).bind(value).execute(&mut *db).await?;
    }
    Ok(())
}
pub async fn transition(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    action: Action,
    input: Change,
) -> Result<Value> {
    if input.expected_version < 1
        || (!input.estimates.is_empty() && action != Action::Approve)
        || (matches!(
            action,
            Action::Reject | Action::Withdraw | Action::Confirm | Action::Cancel
        ) && input.reason.as_deref().unwrap_or("").trim().is_empty())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let member = cmd.require_role(&mut tx, action.role()).await?;
    let h = head(&mut tx, cmd.org, id).await?;
    let target = scopes(&mut tx, cmd.org, id).await?;
    if target.is_empty() {
        return Err(Error::Hidden);
    }
    let mut warehouses = target.iter().map(|s| s.warehouse_id).collect();
    cmd.authorize_warehouses(&mut tx, member, &mut warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let verb = format!("count.{}", action.name());
    if let Some(reply) = cmd
        .claim(&mut tx, member, &verb, id, &digest((id, &input)))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if h.version != input.expected_version {
        return Err(Error::Version);
    }
    let next = action.next(&h.status)?;
    if matches!(
        action,
        Action::Approve | Action::Reject | Action::Confirm | Action::Cancel
    ) {
        independent(&mut tx, cmd.org, id, member, &h, &target, action).await?;
    }
    // Posting may move serialized stock between buckets. Acquire all physical identities first.
    if action == Action::Post {
        sqlx::query("SELECT l.id FROM lot l WHERE l.org_id=$1 AND EXISTS(
        SELECT FROM count_result r JOIN count_scope s ON (s.org_id,s.id)=(r.org_id,r.scope_id) WHERE r.org_id=l.org_id AND r.lot_id=l.id
        AND s.count_doc_id=$2 AND r.actual_qty<>r.book_qty) ORDER BY l.id FOR UPDATE").bind(cmd.org).bind(id).fetch_all(&mut *tx).await?;
    }
    for s in &target {
        lock_control(&mut tx, cmd.org, s.warehouse_id, s.sku_id).await?;
    }
    if matches!(
        action,
        Action::Confirm | Action::Submit | Action::Approve | Action::Post
    ) {
        let (complete, diff, reserved): (bool, bool, bool) =
            sqlx::query_as(include_str!("check.sql"))
                .bind(cmd.org)
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if !complete || (action == Action::Confirm) == diff {
            return Err(Error::State);
        }
        if reserved {
            return Err(Error::Insufficient);
        }
    }
    let mut posting = None;
    match action {
        Action::Freeze => freeze(&mut tx, cmd.org, member, &target).await?,
        Action::Approve => {
            let submitted: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM stock_doc_approval_history
                WHERE org_id=$1 AND doc_id=$2 AND action='submit' AND doc_version=$3 AND reviewed_content=count_review_content($1,$2))")
                .bind(cmd.org).bind(id).bind(h.version).fetch_one(&mut *tx).await?;
            if !submitted {
                return Err(Error::State);
            }
            estimate(&mut tx, cmd.org, id, member, &input.estimates).await?;
        }
        Action::Post => {
            posting = Some(post::apply(&mut tx, cmd.org, member, id, h.version).await?);
        }
        _ => {}
    }
    if matches!(action, Action::Post | Action::Confirm | Action::Cancel) {
        sqlx::query("UPDATE count_scope SET state=$3,released_by=$4,released_at=clock_timestamp(),released_reason=$5,version=version+1
            WHERE org_id=$1 AND count_doc_id=$2").bind(cmd.org).bind(id).bind(if action==Action::Cancel{"cancelled"}else{"released"})
            .bind(member).bind(input.reason.as_deref().unwrap_or("盘点差异已过账")).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE stock_doc SET status=$3,version=version+1,approved_by=CASE WHEN $3='approved' THEN $4 WHEN $3='posted' THEN approved_by END
        WHERE org_id=$1 AND id=$2").bind(cmd.org).bind(id).bind(next).bind(member).execute(&mut *tx).await?;
    if !matches!(action, Action::Post | Action::Freeze) {
        sqlx::query("INSERT INTO stock_doc_approval_history(org_id,id,doc_id,doc_version,action,from_status,to_status,actor_id,occurred_at,reason,reviewed_content)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp(),$9,count_review_content($1,$3))").bind(cmd.org).bind(Uuid::now_v7()).bind(id)
            .bind(h.version+1).bind(action.name()).bind(h.status).bind(next).bind(member).bind(&input.reason).execute(&mut *tx).await?;
    }
    if next == "draft" && action != Action::Freeze {
        sqlx::query("UPDATE count_result r SET estimated_value_minor=NULL FROM count_scope s WHERE (s.org_id,s.id)=(r.org_id,r.scope_id)
            AND r.org_id=$1 AND s.count_doc_id=$2 AND r.estimated_value_minor IS NOT NULL").bind(cmd.org).bind(id).execute(&mut *tx).await?;
    }
    let mut reply = json!({"id":id,"status":next,"version":h.version+1});
    if let Some(p) = posting {
        reply["posting_id"] = json!(p);
    }
    cmd.finish(&mut tx, member, &verb, id, 200, &reply).await?;
    tx.commit().await?;
    Ok(reply)
}
