use super::{Member, ROLES, active_admins, actor, get};
use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::future::Future;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub issuer: String,
    pub subject: Uuid,
    pub roles: Vec<String>,
    pub reason: String,
}

#[derive(Serialize)]
pub enum Change {
    Roles(Vec<String>),
    Warehouses(Vec<Uuid>),
    Cost(bool),
    Status(bool),
}
impl Change {
    fn name(&self) -> &'static str {
        match self {
            Self::Roles(_) => "member.roles.replace",
            Self::Warehouses(_) => "member.warehouse_grants.replace",
            Self::Cost(_) => "member.cost.update",
            Self::Status(_) => "member.status.update",
        }
    }
    fn normalize(&mut self) -> Result<()> {
        match self {
            Self::Roles(v) => roles(v),
            Self::Warehouses(v) => unique(v),
            _ => Ok(()),
        }
    }
}
fn unique<T: Ord>(xs: &mut [T]) -> Result<()> {
    xs.sort();
    if xs.windows(2).any(|w| w[0] == w[1]) {
        return Err(Error::Invalid);
    }
    Ok(())
}
fn roles(xs: &mut [String]) -> Result<()> {
    if xs.is_empty() || xs.iter().any(|r| !ROLES.iter().any(|(code, _)| r == code)) {
        return Err(Error::Invalid);
    }
    unique(xs)
}
fn check_reason(reason: &str) -> Result<&str> {
    let trimmed = reason.trim();
    if !(1..=500).contains(&trimmed.chars().count()) {
        return Err(Error::Invalid);
    }
    Ok(trimmed)
}
fn hash(value: &impl Serialize) -> Vec<u8> {
    Sha256::digest(serde_json::to_vec(value).expect("serializable member command")).to_vec()
}
fn saved(value: Value) -> Result<Member> {
    serde_json::from_value(value).map_err(|e| Error::Database(sqlx::Error::Decode(Box::new(e))))
}

async fn begin<'a>(
    db: &'a PgPool,
    cmd: &Command<'_>,
    target: Option<Uuid>,
) -> Result<(Transaction<'a, Postgres>, Member)> {
    let mut tx = db.begin().await?;
    // This row serializes last-admin decisions, even when two commands target different members.
    sqlx::query("SELECT id FROM organization WHERE id=$1 FOR NO KEY UPDATE")
        .bind(cmd.org)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Denied)?;
    sqlx::query("SELECT id FROM member WHERE org_id=$1 AND ((issuer=$2 AND subject=$3) OR id=$4) ORDER BY id FOR UPDATE")
        .bind(cmd.org).bind(cmd.issuer).bind(cmd.subject.to_string()).bind(target).fetch_all(&mut *tx).await?;
    let admin = actor(&mut tx, cmd.org, cmd.issuer, cmd.subject, true).await?;
    Ok((tx, admin))
}
async fn record(
    db: &mut PgConnection,
    cmd: &Command<'_>,
    admin: &Member,
    name: &str,
    reason: &str,
    before: Option<&Member>,
    after: &Member,
) -> Result<()> {
    let status = if before.is_none() { 201 } else { 200 };
    cmd.save_response(db, admin.member_id, name, status, &json!(after))
        .await?;
    let summarize = |m: &Member| json!({"enabled":m.enabled,"roles":m.roles,"warehouse_ids":m.warehouse_ids,"cost_access":m.cost_access,"version":m.version});
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,resource_id,
        before_summary,after_summary,reason,request_id,correlation_id,occurred_at)
        VALUES($1,$2,$3,$4,$5,$6,'member',$7,$8,$9,$10,$11,$12,clock_timestamp())")
        .bind(cmd.org).bind(Uuid::now_v7()).bind(admin.member_id.to_string()).bind(cmd.issuer).bind(cmd.subject.to_string()).bind(name)
        .bind(after.member_id).bind(before.map(summarize)).bind(summarize(after)).bind(reason).bind(cmd.request_id).bind(cmd.correlation_id)
        .execute(db).await?;
    Ok(())
}
async fn set_roles(db: &mut PgConnection, org: Uuid, id: Uuid, roles: &[String]) -> Result<()> {
    sqlx::query(
        "DELETE FROM member_role WHERE org_id=$1 AND member_id=$2 AND NOT(role_code=ANY($3))",
    )
    .bind(org)
    .bind(id)
    .bind(roles)
    .execute(&mut *db)
    .await?;
    sqlx::query("INSERT INTO member_role(org_id,member_id,role_code) SELECT $1,$2,unnest($3::text[]) ON CONFLICT DO NOTHING")
        .bind(org).bind(id).bind(roles).execute(db).await?;
    Ok(())
}
pub async fn create<F>(
    pool: &PgPool,
    cmd: Command<'_>,
    mut input: Create,
    verify: impl FnOnce() -> F,
) -> Result<Value>
where
    F: Future<Output = Result<bool>>,
{
    roles(&mut input.roles)?;
    input.reason = check_reason(&input.reason)?.to_owned();
    if input.issuer != cmd.issuer || input.subject.is_nil() {
        return Err(Error::Invalid);
    }
    // Check admin and existing receipt before calling the external directory. No DB transaction spans the RPC.
    let known = {
        let mut conn = pool.acquire().await?;
        let admin = actor(&mut conn, cmd.org, cmd.issuer, cmd.subject, true).await?;
        sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM command_result WHERE org_id=$1 AND actor_ref=$2 AND command_type='member.create' AND idem_key=$3)")
            .bind(cmd.org).bind(admin.member_id.to_string()).bind(cmd.key).fetch_one(&mut *conn).await?
    };
    let assigns_admin = input.roles.iter().any(|role| role == "enterprise_admin");
    if !known && assigns_admin {
        return Err(Error::Denied);
    }
    let eligible = if known { Ok(false) } else { verify().await };
    let (mut tx, admin) = begin(pool, &cmd, None).await?;
    let id = Uuid::now_v7();
    let snapshot = if let Some(raw) = cmd
        .claim(&mut tx, admin.member_id, "member.create", id, &hash(&input))
        .await?
    {
        saved(raw)?
    } else {
        if assigns_admin {
            return Err(Error::Denied);
        }
        if !eligible? {
            return Err(Error::Invalid);
        }
        let changed = sqlx::query(
            "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,$3,$4)
            ON CONFLICT(org_id,issuer,subject) DO NOTHING",
        )
        .bind(cmd.org)
        .bind(id)
        .bind(&input.issuer)
        .bind(input.subject.to_string())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed == 0 {
            return Err(Error::MemberExists);
        }
        set_roles(&mut tx, cmd.org, id, &input.roles).await?;
        let after = get(&mut tx, cmd.org, id).await?;
        record(
            &mut tx,
            &cmd,
            &admin,
            "member.create",
            &input.reason,
            None,
            &after,
        )
        .await?;
        after
    };
    let current = get(&mut tx, cmd.org, snapshot.member_id).await?;
    let reply = snapshot.detail(&admin, &current, active_admins(&mut tx, cmd.org).await?);
    tx.commit().await?;
    Ok(reply)
}

async fn grantable(db: &mut PgConnection, org: Uuid, admin: &Member, ids: &[Uuid]) -> Result<()> {
    if ids
        .iter()
        .any(|id| admin.warehouse_ids.binary_search(id).is_err())
    {
        return Err(Error::Denied);
    }
    let allowed:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM warehouse WHERE org_id=$1 AND id=ANY($2) AND enabled AND NOT system_managed ORDER BY id FOR SHARE")
        .bind(org).bind(ids).fetch_all(db).await?;
    if allowed != ids {
        return Err(Error::Denied);
    }
    Ok(())
}
async fn authorize(
    db: &mut PgConnection,
    org: Uuid,
    admin: &Member,
    target: &Member,
    change: &Change,
) -> Result<()> {
    let own = admin.member_id == target.member_id;
    match change {
        Change::Roles(roles) => {
            if own && roles.iter().any(|x| !target.roles.contains(x)) {
                return Err(Error::Denied);
            }
            if !target.admin() && roles.iter().any(|x| x == "enterprise_admin") {
                return Err(Error::Denied);
            }
        }
        Change::Warehouses(ids) => {
            if !admin.covers(target) {
                return Err(Error::Denied);
            }
            let adds: Vec<_> = ids
                .iter()
                .filter(|id| target.warehouse_ids.binary_search(id).is_err())
                .copied()
                .collect();
            if own && !adds.is_empty() {
                return Err(Error::Denied);
            }
            grantable(db, org, admin, &adds).await?;
        }
        Change::Cost(true) if !admin.cost_access || (own && !target.cost_access) => {
            return Err(Error::Denied);
        }
        Change::Status(true) if !target.enabled => {
            if own || !admin.can_restore(target) {
                return Err(Error::Denied);
            }
            grantable(db, org, admin, &target.warehouse_ids).await?;
        }
        _ => {}
    }
    Ok(())
}

pub async fn update(
    pool: &PgPool,
    cmd: Command<'_>,
    id: Uuid,
    version: i64,
    reason: &str,
    mut change: Change,
) -> Result<Value> {
    let reason = check_reason(reason)?;
    if version <= 0 {
        return Err(Error::Invalid);
    }
    change.normalize()?;
    let (mut tx, admin) = begin(pool, &cmd, Some(id)).await?;
    let target = get(&mut tx, cmd.org, id).await?;
    authorize(&mut tx, cmd.org, &admin, &target, &change).await?;
    let name = change.name();
    let receipt = cmd
        .claim(
            &mut tx,
            admin.member_id,
            name,
            id,
            &hash(&(id, version, reason, &change)),
        )
        .await?;
    let count = active_admins(&mut tx, cmd.org).await?;
    if let Some(raw) = receipt {
        let reply = saved(raw)?.detail(&admin, &target, count);
        tx.commit().await?;
        return Ok(reply);
    }
    if target.version != version {
        return Err(Error::MemberVersion(target.version));
    }
    let changed = match &change {
        Change::Roles(roles) => roles != &target.roles,
        Change::Warehouses(ids) => ids != &target.warehouse_ids,
        Change::Cost(v) => *v != target.cost_access,
        Change::Status(v) => *v != target.enabled,
    };
    if changed {
        if !target.can_remove_admin(count)
            && (matches!(change, Change::Status(false))
                || matches!(&change,Change::Roles(r) if !r.iter().any(|s|s=="enterprise_admin")))
        {
            return Err(Error::State);
        }
        match change {
            Change::Roles(r) => set_roles(&mut tx, cmd.org, id, &r).await?,
            Change::Warehouses(ids) => {
                sqlx::query("DELETE FROM warehouse_grant WHERE org_id=$1 AND member_id=$2 AND NOT(warehouse_id=ANY($3))")
                    .bind(cmd.org).bind(id).bind(&ids).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO warehouse_grant(org_id,member_id,warehouse_id) SELECT $1,$2,unnest($3::uuid[]) ON CONFLICT DO NOTHING")
                    .bind(cmd.org).bind(id).bind(ids).execute(&mut *tx).await?;
            }
            Change::Cost(v) => {
                sqlx::query("UPDATE member SET cost_access=$3 WHERE org_id=$1 AND id=$2")
                    .bind(cmd.org)
                    .bind(id)
                    .bind(v)
                    .execute(&mut *tx)
                    .await?;
            }
            Change::Status(v) => {
                sqlx::query("UPDATE member SET enabled=$3 WHERE org_id=$1 AND id=$2")
                    .bind(cmd.org)
                    .bind(id)
                    .bind(v)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        sqlx::query("UPDATE member SET version=version+1 WHERE org_id=$1 AND id=$2")
            .bind(cmd.org)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let after = get(&mut tx, cmd.org, id).await?;
    record(&mut tx, &cmd, &admin, name, reason, Some(&target), &after).await?;
    let viewer = if id == admin.member_id {
        &after
    } else {
        &admin
    };
    let mut response = after.detail(viewer, &after, active_admins(&mut tx, cmd.org).await?);
    if !viewer.enabled || !viewer.admin() {
        response["allowed_actions"] = json!([]);
    }
    tx.commit().await?;
    Ok(response)
}
