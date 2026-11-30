use crate::command::{Command, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

const ACTION: &str = "platform.organization.admin.bind";
const ROLE: &str = "enterprise_admin";

#[derive(Serialize, FromRow)]
pub struct Organization {
    pub org_id: Uuid,
    pub name: String,
    pub timezone: String,
    pub admin_bindings: i64,
    pub enabled_bindings: i64,
}

const ORGANIZATIONS: &str =
    "SELECT o.id AS org_id, o.name, o.timezone, a.admin_bindings, a.enabled_bindings
    FROM organization o CROSS JOIN LATERAL (
        SELECT count(*) AS admin_bindings, count(*) FILTER (WHERE m.enabled) AS enabled_bindings
        FROM member_role r JOIN member m ON (m.org_id,m.id)=(r.org_id,r.member_id)
        WHERE r.org_id=o.id AND r.role_code='enterprise_admin'
    ) a";

pub async fn organizations(
    db: &PgPool,
    after: Option<Uuid>,
    search: Option<&str>,
    limit: i64,
) -> Result<Vec<Organization>> {
    let sql = format!(
        "{ORGANIZATIONS}
        WHERE ($1::uuid IS NULL OR o.id>$1)
        AND ($2::text IS NULL OR o.id=$3 OR strpos(lower(o.name),lower($2))>0)
        ORDER BY o.id LIMIT $4"
    );
    Ok(sqlx::query_as(&sql)
        .bind(after)
        .bind(search)
        .bind(search.and_then(|value| Uuid::parse_str(value).ok()))
        .bind(limit)
        .fetch_all(db)
        .await?)
}

pub async fn organization(db: &PgPool, org: Uuid) -> Result<Organization> {
    let sql = format!("{ORGANIZATIONS} WHERE o.id=$1");
    sqlx::query_as(&sql)
        .bind(org)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Hidden)
}

#[derive(FromRow, PartialEq, Eq)]
pub struct AdminBinding {
    pub member_id: Uuid,
    pub issuer: String,
    pub subject: String,
    pub enabled: bool,
    version: i64,
}

pub async fn admin_bindings(db: &mut PgConnection, org: Uuid) -> Result<Vec<AdminBinding>> {
    Ok(sqlx::query_as(
        "SELECT m.id AS member_id,m.issuer,m.subject,m.enabled,m.version
        FROM member_role r JOIN member m ON (m.org_id,m.id)=(r.org_id,r.member_id)
        WHERE r.org_id=$1 AND r.role_code='enterprise_admin' ORDER BY m.id",
    )
    .bind(org)
    .fetch_all(db)
    .await?)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingMode {
    First,
    Recovery,
    Additional,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub subject: Uuid,
    pub mode: BindingMode,
    pub reason: String,
}

pub struct Check {
    pub admins: Vec<AdminBinding>,
    pub mode: Option<BindingMode>,
    pub target_eligible: bool,
}

pub async fn bind(
    db: &PgPool,
    cmd: Command<'_>,
    input: Binding,
    check: Result<Check>,
) -> Result<Value> {
    let reason = input.reason.trim();
    if input.subject.is_nil() || !(1..=500).contains(&reason.chars().count()) {
        return Err(Error::Invalid);
    }
    let hash = Sha256::digest(
        serde_json::to_vec(&(cmd.issuer, input.subject, input.mode, reason))
            .expect("serializable platform command"),
    );
    let mut tx = db.begin().await?;
    sqlx::query("SELECT id FROM organization WHERE id=$1 FOR NO KEY UPDATE")
        .bind(cmd.org)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Hidden)?;
    if let Some(reply) = cmd
        .claim(&mut tx, cmd.subject, ACTION, input.subject, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }

    let check = check?;
    if check.mode != Some(input.mode) || check.admins != admin_bindings(&mut tx, cmd.org).await? {
        return Err(Error::State);
    }
    if !check.target_eligible {
        return Err(Error::Invalid);
    }

    let subject = input.subject.to_string();
    let existing: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id,enabled FROM member WHERE org_id=$1 AND issuer=$2 AND subject=$3 FOR UPDATE",
    )
    .bind(cmd.org)
    .bind(cmd.issuer)
    .bind(&subject)
    .fetch_optional(&mut *tx)
    .await?;
    let member = match existing {
        Some((_, false)) => return Err(Error::State),
        Some((id, true)) if check.admins.iter().any(|admin| admin.member_id == id) => {
            return Err(Error::State);
        }
        Some((id, true)) => id,
        None => {
            let id = Uuid::now_v7();
            sqlx::query("INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,$3,$4)")
                .bind(cmd.org)
                .bind(id)
                .bind(cmd.issuer)
                .bind(&subject)
                .execute(&mut *tx)
                .await?;
            id
        }
    };
    sqlx::query("INSERT INTO member_role(org_id,member_id,role_code) VALUES($1,$2,$3)")
        .bind(cmd.org)
        .bind(member)
        .bind(ROLE)
        .execute(&mut *tx)
        .await?;
    if existing.is_some() {
        sqlx::query("UPDATE member SET version=version+1 WHERE org_id=$1 AND id=$2")
            .bind(cmd.org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
    }
    let result = json!({"org_id":cmd.org,"member_id":member,"issuer":cmd.issuer,"subject":input.subject,"mode":input.mode});
    cmd.save_response(&mut tx, cmd.subject, ACTION, 200, &result)
        .await?;
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,
        resource_id,after_summary,reason,request_id,correlation_id,occurred_at)
        VALUES($1,$2,$3,$4,$5,$6,'member',$7,$8,$9,$10,$11,clock_timestamp())")
        .bind(cmd.org).bind(Uuid::now_v7()).bind(format!("platform:{}", cmd.subject))
        .bind(cmd.issuer).bind(cmd.subject.to_string()).bind(ACTION).bind(member)
        .bind(&result).bind(reason).bind(cmd.request_id).bind(cmd.correlation_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateOrganization {
    pub org_id: Uuid,
    pub name: String,
    pub timezone: String,
    pub reason: String,
}

pub async fn create_organization(
    db: &PgPool,
    cmd: Command<'_>,
    input: CreateOrganization,
) -> Result<Value> {
    const ACTION: &str = "platform.organization.create";
    let name = input.name.trim();
    let timezone = input.timezone.trim();
    let reason = input.reason.trim();
    if input.org_id != cmd.org
        || cmd.org.is_nil()
        || !(1..=128).contains(&name.chars().count())
        || !(1..=500).contains(&reason.chars().count())
        || !(1..=64).contains(&timezone.len())
    {
        return Err(Error::Invalid);
    }
    let hash = Sha256::digest(
        serde_json::to_vec(&(cmd.issuer, name, timezone, reason))
            .expect("serializable platform command"),
    );
    let mut tx = db.begin().await?;
    let known_timezone: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name=$1)")
            .bind(timezone)
            .fetch_one(&mut *tx)
            .await?;
    if !known_timezone {
        return Err(Error::Invalid);
    }

    // The proposed organization ID makes retries use the same tenant and receipt key.
    let inserted = sqlx::query(
        "INSERT INTO organization(id,name,timezone) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",
    )
    .bind(cmd.org)
    .bind(name)
    .bind(timezone)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if let Some(reply) = cmd
        .claim(&mut tx, cmd.subject, ACTION, cmd.org, &hash)
        .await?
    {
        tx.commit().await?;
        return Ok(reply);
    }
    if !inserted {
        return Err(Error::State);
    }

    let result = json!({"org_id":cmd.org,"name":name,"timezone":timezone,"admin_bindings":0,"enabled_bindings":0});
    cmd.save_response(&mut tx, cmd.subject, ACTION, 201, &result)
        .await?;
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,
        resource_id,after_summary,reason,request_id,correlation_id,occurred_at)
        VALUES($1,$2,$3,$4,$5,$6,'organization',$1,$7,$8,$9,$10,clock_timestamp())")
        .bind(cmd.org).bind(Uuid::now_v7()).bind(format!("platform:{}",cmd.subject))
        .bind(cmd.issuer).bind(cmd.subject.to_string()).bind(ACTION).bind(&result)
        .bind(reason).bind(cmd.request_id).bind(cmd.correlation_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(result)
}
