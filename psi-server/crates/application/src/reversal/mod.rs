mod post;
mod replacement;
use crate::command::{Command, Error, Result};
use chrono::NaiveDate;
pub use replacement::{Corrected, Replacement};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub const READ_ROLES: &[&str] = &["warehouse_operator", "warehouse_supervisor"];
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub original_posting_id: Uuid,
    pub original_line_ids: Option<Vec<Uuid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement: Option<Replacement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_opening_version: Option<i64>,
    pub business_date: NaiveDate,
    pub reason: String,
    pub evidence_ref: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub expected_version: i64,
    pub reason: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Submit,
    Reject,
    Approve,
    Post,
    Cancel,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Submit => "reversal.submit",
            Self::Reject => "reversal.reject",
            Self::Approve => "reversal.approve",
            Self::Post => "reversal.post",
            Self::Cancel => "reversal.cancel",
        }
    }
}
fn digest(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable reversal command")).to_vec()
}

#[derive(sqlx::FromRow)]
struct Original {
    id: Uuid,
    doc_id: Uuid,
    kind: String,
    lines: Vec<Uuid>,
    warehouses: Vec<Uuid>,
    finance_status: Option<String>,
    partner_id: Option<Uuid>,
    due_on: Option<NaiveDate>,
}
async fn original(db: &mut PgConnection, org: Uuid, posting: Uuid) -> Result<Original> {
    let h=sqlx::query_as("SELECT p.id,p.doc_id,d.kind,t.finance_status,t.partner_id,t.due_on,
        ARRAY(SELECT id FROM stock_doc_line l WHERE (l.org_id,l.doc_id)=(p.org_id,p.doc_id) ORDER BY id) lines,
        ARRAY(SELECT DISTINCT warehouse_id FROM reversal_original_scope l WHERE (l.org_id,l.doc_id)=(p.org_id,p.doc_id) ORDER BY warehouse_id) warehouses
        FROM posting p JOIN stock_doc d ON (d.org_id,d.id)=(p.org_id,p.doc_id)
        LEFT JOIN trade_posting t ON (t.org_id,t.posting_id)=(p.org_id,p.id)
        WHERE p.org_id=$1 AND p.id=$2 AND p.sealed_at IS NOT NULL AND d.status='posted' FOR UPDATE OF p")
        .bind(org).bind(posting).fetch_optional(db).await?.ok_or(Error::Hidden)?;
    Ok(h)
}
fn supported(h: &Original) -> bool {
    matches!(
        (h.kind.as_str(), h.finance_status.as_deref()),
        (
            "receipt" | "shipment" | "sales_return" | "purchase_return",
            Some("booked")
        ) | (
            "opening"
                | "loss"
                | "quality_change"
                | "count_adjust"
                | "transfer_dispatch"
                | "transfer_receive"
                | "transfer_back",
            None
        )
    )
}
pub async fn create(pool: &PgPool, cmd: Command<'_>, mut input: Draft) -> Result<Value> {
    if input.reason.trim().is_empty() || input.reason.chars().count() > 500 {
        return Err(Error::Invalid);
    }
    if let Some(lines) = &mut input.original_line_ids {
        lines.sort_unstable();
    }
    let mut tx = pool.begin().await?;
    let mut h = original(&mut tx, cmd.org, input.original_posting_id).await?;
    let member = if h.kind == "opening" {
        cmd.require_capability(&mut tx, "opening.import").await?
    } else {
        cmd.require_role(&mut tx, "warehouse_operator").await?
    };
    if let Some(replacement) = &input.replacement {
        h.warehouses.extend(replacement.scope(&h.kind)?);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let doc = Uuid::now_v7();
    if let Some(reply) = cmd
        .claim(&mut tx, member, "reversal.create", doc, &digest(&input))
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if let Some(replacement) = &input.replacement {
        replacement.check(&mut tx, cmd.org, &h).await?;
    } else if !supported(&h) {
        return Err(Error::State);
    }
    match (h.kind.as_str(), input.expected_opening_version) {
        ("opening", Some(v)) if v > 0 => check_opening(&mut tx, cmd.org, h.id, v).await?,
        ("opening", _) | (_, Some(_)) => return Err(Error::Invalid),
        (_, None) => {}
    }
    if h.lines.is_empty()
        || input
            .original_line_ids
            .as_ref()
            .is_some_and(|ids| ids != &h.lines)
    {
        return Err(Error::Invalid);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, true)
        .await?;
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by,partner_id,reason,evidence_ref,opening_source_version)
        VALUES($1,$2,$3,'reversal','draft',$4,$5,$6,$7,$8,$9)").bind(cmd.org).bind(doc).bind(format!("RV-{doc}"))
        .bind(input.business_date).bind(member).bind(h.partner_id).bind(input.reason).bind(input.evidence_ref).bind(input.expected_opening_version).execute(&mut *tx).await?;
    if let Some(proposal) = &input.replacement {
        sqlx::query("INSERT INTO rejected_trade_correction(org_id,doc_id,original_posting_id,original_version,rejected_event_id,proposal,warehouses)
            VALUES($1,$2,$3,$4,$5,$6,$7)").bind(cmd.org).bind(doc).bind(h.id).bind(proposal.expected_version)
            .bind(proposal.rejected_event_id).bind(serde_json::to_value(proposal).expect("serializable correction")).bind(&h.warehouses)
            .execute(&mut *tx).await?;
    }
    for original_id in &h.lines {
        let line = Uuid::now_v7();
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,unit_qty,
            base_per_unit,sku_description,tracking_mode) SELECT org_id,$3,$4,line_no,warehouse_id,sku_id,lot_id,base_qty,unit_code,
            unit_qty,base_per_unit,sku_description,tracking_mode FROM stock_doc_line WHERE org_id=$1 AND id=$2")
            .bind(cmd.org).bind(original_id).bind(line).bind(doc).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO reversal_source(org_id,doc_line_id,doc_id,original_line_id) VALUES($1,$2,$3,$4)")
            .bind(cmd.org).bind(line).bind(doc).bind(original_id).execute(&mut *tx).await?;
    }
    let reply = detail(&mut tx, cmd.org, member, doc).await?;
    cmd.finish(&mut tx, member, "reversal.create", doc, 201, &reply)
        .await?;
    tx.commit().await?;
    Ok(reply)
}
async fn check_opening(
    db: &mut PgConnection,
    org: Uuid,
    posting: Uuid,
    expected: i64,
) -> Result<()> {
    let (version, state): (i64,String) = sqlx::query_as("SELECT version,status FROM opening_import WHERE org_id=$1 AND posting_id=$2 AND kind='stock' FOR UPDATE")
        .bind(org).bind(posting).fetch_optional(db).await?.ok_or(Error::State)?;
    if version != expected {
        return Err(Error::Version);
    }
    if state != "posted" {
        return Err(Error::State);
    }
    Ok(())
}

pub async fn read(
    db: &mut PgConnection,
    org: Uuid,
    issuer: &str,
    subject: Uuid,
    doc: Uuid,
) -> Result<Value> {
    let m = crate::members::actor(db, org, issuer, subject, false).await?;
    let view = detail(db, org, m.member_id, doc).await?;
    let allowed = if view.get("expected_opening_version").is_some() {
        m.direct_capabilities.iter().any(|c| {
            c == "opening.read"
                || (c == "opening.import" && view["created_by"] == serde_json::json!(m.member_id))
        })
    } else {
        m.roles.iter().any(|r| READ_ROLES.contains(&r.as_str()))
    };
    if !allowed {
        return Err(Error::Denied);
    }
    Ok(view)
}
async fn detail(db: &mut PgConnection, org: Uuid, member: Uuid, doc: Uuid) -> Result<Value> {
    sqlx::query_scalar(include_str!("detail.sql"))
        .bind(org)
        .bind(member)
        .bind(doc)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Hidden)
}
async fn check_dependencies(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    h: &Original,
) -> Result<()> {
    let blockers: Option<Value> = sqlx::query_scalar(include_str!("dependencies.sql"))
        .bind(org)
        .bind(&h.lines)
        .bind(h.id)
        .bind(member)
        .fetch_optional(db)
        .await?;
    match blockers {
        Some(refs) => Err(Error::ReversalDependency(refs)),
        None => Ok(()),
    }
}
// The caller holds the original posting row lock. A competing correction can only
// become effective before we acquired that lock or after this transaction ends.
async fn check_unreversed(
    db: &mut PgConnection,
    org: Uuid,
    member: Uuid,
    doc: Uuid,
    h: &Original,
) -> Result<()> {
    let previous: Option<Uuid> = sqlx::query_scalar("SELECT doc_id FROM reversal_source
        WHERE org_id=$1 AND original_line_id=ANY($2) AND doc_id<>$3 AND effective_posting_id IS NOT NULL
        ORDER BY doc_id LIMIT 1")
        .bind(org).bind(&h.lines).bind(doc).fetch_optional(&mut *db).await?;
    if let Some(id) = previous {
        let visible = match detail(db, org, member, id).await {
            Ok(_) => Some(id),
            Err(Error::Hidden) => None,
            Err(error) => return Err(error),
        };
        return Err(Error::AlreadyReversed(visible));
    }
    Ok(())
}
struct Review<'a> {
    org: Uuid,
    doc: Uuid,
    member: Uuid,
    reason: Option<&'a str>,
    content: Value,
}
impl Review<'_> {
    async fn record(&self, db: &mut PgConnection, action: Action) -> Result<()> {
        let (event, state) = match action {
            Action::Submit => ("submit", "submitted"),
            Action::Reject => ("reject", "draft"),
            Action::Approve => ("approve", "approved"),
            Action::Cancel => ("cancel", "cancelled"),
            Action::Post => return Err(Error::State),
        };
        sqlx::query(include_str!("review.sql"))
            .bind(self.org)
            .bind(self.doc)
            .bind(self.member)
            .bind(event)
            .bind(state)
            .bind(self.reason)
            .bind(Uuid::now_v7())
            .bind(&self.content)
            .execute(db)
            .await?;
        Ok(())
    }
}
pub async fn act(
    pool: &PgPool,
    cmd: Command<'_>,
    doc: Uuid,
    action: Action,
    input: Decision,
) -> Result<(i32, Value)> {
    if input.expected_version < 1
        || input
            .reason
            .as_ref()
            .is_some_and(|v| v.chars().count() > 500)
        || (matches!(action, Action::Cancel | Action::Reject)
            && input.reason.as_deref().unwrap_or("").trim().is_empty())
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    let roles: &[&str] = match action {
        Action::Approve | Action::Reject => &["warehouse_supervisor"],
        Action::Submit | Action::Post => &["warehouse_operator"],
        Action::Cancel => READ_ROLES,
    };
    let (status,version,creator,opening_version):(String,i64,Uuid,Option<i64>)=sqlx::query_as("SELECT status,version,created_by,opening_source_version FROM stock_doc WHERE org_id=$1 AND id=$2 AND kind='reversal' FOR UPDATE")
        .bind(cmd.org).bind(doc).fetch_optional(&mut *tx).await?.ok_or(Error::Hidden)?;
    let member = if opening_version.is_some() {
        cmd.require_capability(
            &mut tx,
            match action {
                Action::Approve | Action::Reject => "opening.approve",
                Action::Post => "opening.post",
                Action::Submit | Action::Cancel => "opening.import",
            },
        )
        .await?
    } else {
        cmd.require_any_role(&mut tx, roles).await?
    };
    let view = detail(&mut tx, cmd.org, member, doc).await?;
    let source =
        serde_json::from_value(view["original_posting_id"].clone()).map_err(|_| Error::State)?;
    let mut h = original(&mut tx, cmd.org, source).await?;
    let replacement = replacement::proposal(&view)?;
    if let Some(proposal) = &replacement {
        h.warehouses.extend(proposal.scope(&h.kind)?);
    }
    cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, false)
        .await
        .map_err(Error::hide_denied)?;
    let request = sqlx::query_as::<_, (String, Option<Uuid>)>(
        "SELECT state,hold_id FROM reversal_request WHERE org_id=$1 AND doc_id=$2 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(doc)
    .fetch_optional(&mut *tx)
    .await?;
    let state = request.as_ref().map(|(s, _)| s.as_str());
    let saved = cmd
        .claim(&mut tx, member, action.name(), doc, &digest(&(doc, &input)))
        .await?;
    if let Some(prior) = saved {
        if !matches!(
            prior["hold_state"].as_str(),
            Some("acquiring" | "cancelling")
        ) || prior["posted"] == true
        {
            tx.commit().await?;
            return Ok((200, prior));
        }
        if action == Action::Post && !matches!(state, Some("posted" | "held")) {
            check_unreversed(&mut tx, cmd.org, member, doc, &h).await?;
        }
        if action != Action::Post || state != Some("held") {
            if action == Action::Post && !matches!(state, Some("acquiring" | "posted")) {
                return Err(Error::State);
            }
            let current = detail(&mut tx, cmd.org, member, doc).await?;
            let code = if matches!(state, Some("acquiring" | "cancelling")) {
                202
            } else {
                200
            };
            if code == 200 {
                cmd.save_response(&mut tx, member, action.name(), 200, &current)
                    .await?;
            }
            tx.commit().await?;
            return Ok((code, current));
        }
    }
    if (h.kind == "opening") != opening_version.is_some() {
        return Err(Error::State);
    }
    if !matches!(action, Action::Cancel | Action::Reject) {
        check_unreversed(&mut tx, cmd.org, member, doc, &h).await?;
        if let Some(proposal) = &replacement {
            proposal.check(&mut tx, cmd.org, &h).await?;
        }
        if let Some(expected) = opening_version {
            check_opening(&mut tx, cmd.org, h.id, expected).await?;
        }
    }
    if version != input.expected_version {
        return Err(Error::Version);
    }
    if action != Action::Cancel {
        cmd.authorize_warehouses(&mut tx, member, &mut h.warehouses, true)
            .await?;
    }
    let mut review = Review {
        org: cmd.org,
        doc,
        member,
        reason: input.reason.as_deref(),
        content: serde_json::json!({
            "original_posting_id":h.id,"original_line_ids":view["original_line_ids"],"business_date":view["business_date"],
            "reason":view["reason"],"evidence_ref":view["evidence_ref"],"expected_opening_version":opening_version
        }),
    };
    if replacement.is_some() {
        review.content["replacement"] = view["replacement"].clone();
    }
    match action {
        Action::Submit if status == "draft" => {
            if (replacement.is_none() && !supported(&h))
                || view["original_line_ids"] != serde_json::json!(h.lines)
            {
                return Err(Error::State);
            }
            review.record(&mut tx, action).await?;
        }
        Action::Reject if status == "submitted" => {
            if member == creator {
                return Err(Error::Denied);
            }
            review.record(&mut tx, action).await?;
        }
        Action::Approve if matches!(status.as_str(), "draft" | "submitted") => {
            if member == creator {
                return Err(Error::Denied);
            }
            if (replacement.is_none() && !supported(&h))
                || view["original_line_ids"] != serde_json::json!(h.lines)
            {
                return Err(Error::State);
            }
            check_dependencies(&mut tx, cmd.org, member, &h).await?;
            if status == "draft" {
                review.record(&mut tx, Action::Submit).await?;
            }
            review.record(&mut tx, action).await?;
            if h.finance_status.is_some() && replacement.is_none() {
                sqlx::query("INSERT INTO reversal_request(org_id,doc_id,request_id,original_posting_id,request_hash,state,acquire_unresolved)
                    VALUES($1,$2,$2,$3,$4,'acquiring',false)").bind(cmd.org).bind(doc).bind(h.id)
                    .bind(digest(&(cmd.org,h.id,&h.lines))).execute(&mut *tx).await?;
            }
        }
        Action::Cancel if matches!(status.as_str(), "draft" | "submitted" | "approved") => {
            sqlx::query("UPDATE reversal_request SET state=CASE WHEN state='denied' OR (hold_id IS NULL AND NOT acquire_unresolved AND lease_id IS NULL)
                THEN 'cancelled' ELSE 'cancelling' END,next_attempt_at=now() WHERE org_id=$1 AND doc_id=$2 AND state IN ('acquiring','held','denied')")
                .bind(cmd.org).bind(doc).execute(&mut *tx).await?;
            review.record(&mut tx, action).await?;
        }
        Action::Post if status == "approved" => {
            if let Some(proposal) = &replacement {
                if view["proof_status"] != "verified" {
                    return Err(Error::State);
                }
                post::apply(&mut tx, &cmd, member, doc, &h, None).await?;
                proposal.apply(&mut tx, &cmd, member, doc, &h).await?;
            } else if !supported(&h) {
                return Err(Error::State);
            } else if h.finance_status.is_none() || state == Some("held") {
                post::apply(
                    &mut tx,
                    &cmd,
                    member,
                    doc,
                    &h,
                    request.and_then(|(_, id)| id),
                )
                .await?;
            } else if state != Some("acquiring") {
                return Err(Error::State);
            }
        }
        _ => return Err(Error::State),
    }
    let reply = detail(&mut tx, cmd.org, member, doc).await?;
    let code = if matches!(
        reply["hold_state"].as_str(),
        Some("acquiring" | "cancelling")
    ) {
        202
    } else {
        200
    };
    if action == Action::Post && code == 202 {
        cmd.save_response(&mut tx, member, action.name(), code, &reply)
            .await?;
    } else {
        cmd.finish(&mut tx, member, action.name(), doc, code, &reply)
            .await?;
    }
    tx.commit().await?;
    Ok((code, reply))
}
