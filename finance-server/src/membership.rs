use crate::{
    App, audit, audit_with_id,
    auth::{self, Actor, Identity, ROLES, advisory},
    directory,
    error::{Error, Result, check_version, nonempty, parse},
    missing,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Member {
    org_id: Uuid,
    id: Uuid,
    issuer: String,
    subject: String,
    enabled: bool,
    version: i64,
    roles: Vec<String>,
}
impl Member {
    pub fn value(&self) -> Value {
        json!({"org_id":self.org_id,"member_id":self.id,"issuer":self.issuer,"subject":self.subject,
               "enabled":self.enabled,"version":self.version,"roles":self.roles,"read_at":chrono::Utc::now()})
    }
    fn snapshot(&self) -> Value {
        json!({"enabled":self.enabled,"version":self.version,"roles":self.roles})
    }
}

pub async fn member(conn: &mut PgConnection, org: Uuid, id: Uuid) -> Result<Member> {
    missing(
        sqlx::query_as(
            "SELECT m.*,ARRAY(SELECT role FROM finance_role r
        WHERE r.org_id=m.org_id AND r.member_id=m.id ORDER BY role) AS roles
        FROM finance_member m WHERE org_id=$1 AND id=$2",
        )
        .bind(org)
        .bind(id)
        .fetch_optional(conn)
        .await?,
    )
}

#[derive(Deserialize)]
struct Create {
    issuer: String,
    subject: Uuid,
    roles: Vec<String>,
    reason: String,
}
#[derive(Deserialize)]
struct Roles {
    roles: Vec<String>,
    expected_version: i64,
    reason: String,
}
#[derive(Deserialize)]
struct Status {
    enabled: bool,
    expected_version: i64,
    reason: String,
}

fn role_set(roles: Vec<String>) -> Result<Vec<String>> {
    let set = roles.into_iter().collect::<BTreeSet<_>>();
    if set.is_empty() || set.iter().any(|r| !ROLES.contains(&r.as_str())) {
        return Err(Error::invalid("INVALID_ROLES"));
    }
    Ok(set.into_iter().collect())
}

pub async fn verify_create(app: &App, actor: &Actor, body: &Value) -> Result<()> {
    let req: Create = parse(body.clone())?;
    nonempty(&req.reason, 500)?;
    nonempty(&req.issuer, 500)?;
    role_set(req.roles)?;
    if req.subject.is_nil() {
        return Err(Error::invalid("INVALID_SUBJECT"));
    }
    if app.account.is_some() {
        return auth::verify_subject(app.account.as_ref(), actor.org, &req.issuer, req.subject)
            .await;
    }
    let eligible: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM finance_demo_credential WHERE subject=$1)")
            .bind(req.subject.to_string())
            .fetch_one(&app.db)
            .await?;
    if !app.simulation || req.issuer != "urn:psi:finance-demo" || !eligible {
        return Err(Error::invalid("SUBJECT_NOT_ELIGIBLE"));
    }
    Ok(())
}

pub async fn create(
    conn: &mut PgConnection,
    actor: &Actor,
    body: Value,
    request_id: Uuid,
) -> Result<Value> {
    let req: Create = parse(body)?;
    let roles = role_set(req.roles)?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query("INSERT INTO finance_member (org_id,id,issuer,subject) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING")
        .bind(actor.org).bind(id).bind(&req.issuer).bind(req.subject.to_string()).execute(&mut *conn).await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::conflict("MEMBER_ALREADY_EXISTS"));
    }
    replace_roles(conn, actor.org, id, &roles).await?;
    let after = member(conn, actor.org, id).await?;
    audit_with_id(
        conn,
        actor.org,
        request_id,
        Some(actor.id),
        "member.create",
        Some(id),
        json!({"correlation_id":request_id,"http_status":201,"reason":req.reason.trim(),"before":null,"after":after.snapshot()}),
    )
    .await?;
    let mut response = after.value();
    response["correlation_id"] = json!(request_id);
    Ok(response)
}

async fn replace_roles(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
    roles: &[String],
) -> Result<()> {
    sqlx::query("DELETE FROM finance_role WHERE org_id=$1 AND member_id=$2")
        .bind(org)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO finance_role (org_id,member_id,role) SELECT $1,$2,unnest($3::text[])")
        .bind(org)
        .bind(id)
        .bind(roles)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn update(
    conn: &mut PgConnection,
    actor: &Actor,
    id: Uuid,
    action: &str,
    body: Value,
    request_id: Uuid,
) -> Result<Value> {
    sqlx::query("SELECT id FROM finance_member WHERE org_id=$1 AND id=$2 FOR UPDATE")
        .bind(actor.org)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(Error::missing)?;
    let prior = member(conn, actor.org, id).await?;
    let (roles, enabled, expected, reason) = if action == "member.roles" {
        let req: Roles = parse(body)?;
        (
            role_set(req.roles)?,
            prior.enabled,
            req.expected_version,
            req.reason,
        )
    } else {
        let req: Status = parse(body)?;
        (
            prior.roles.clone(),
            req.enabled,
            req.expected_version,
            req.reason,
        )
    };
    let reason = nonempty(&reason, 500)?;
    check_version(prior.version, expected)?;
    if actor.id == id && roles.iter().any(|r| !prior.roles.contains(r)) {
        return Err(Error::forbidden());
    }
    if enabled && roles.is_empty() {
        return Err(Error::invalid("INVALID_ROLES"));
    }
    if prior.enabled == enabled && prior.roles == roles {
        return Ok(prior.value());
    }
    if prior.enabled
        && prior.roles.iter().any(|r| r == "admin")
        && (!enabled || !roles.iter().any(|r| r == "admin"))
    {
        let admins: i64 = sqlx::query_scalar("SELECT count(*) FROM finance_member m JOIN finance_role r
            ON r.org_id=m.org_id AND r.member_id=m.id WHERE m.org_id=$1 AND r.role='admin' AND m.enabled")
            .bind(actor.org).fetch_one(&mut *conn).await?;
        if admins <= 1 {
            return Err(Error::conflict("STATE_CONFLICT"));
        }
    }
    if roles != prior.roles {
        replace_roles(conn, actor.org, id, &roles).await?;
    }
    sqlx::query("UPDATE finance_member SET enabled=$3,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(actor.org)
        .bind(id)
        .bind(enabled)
        .execute(&mut *conn)
        .await?;
    let current = member(conn, actor.org, id).await?;
    audit_with_id(
        conn,
        actor.org,
        request_id,
        Some(actor.id),
        action,
        Some(id),
        json!({"correlation_id":request_id,"http_status":200,"reason":reason,"before":prior.snapshot(),"after":current.snapshot()}),
    )
    .await?;
    let mut response = current.value();
    response["correlation_id"] = json!(request_id);
    Ok(response)
}

pub async fn command_lock(conn: &mut PgConnection, org: Uuid) -> Result<()> {
    advisory(conn, &format!("finance-members:{org}")).await
}

pub fn access(actor: &Actor, payment_enabled: bool) -> Value {
    let mut capabilities = Vec::new();
    if actor.has("admin") {
        capabilities.extend([
            "member.directory.read",
            "member.roles.replace",
            "member.status.update",
            "bank_account.write",
        ]);
    }
    if actor.has("cashier") {
        capabilities.extend(["settlement.create", "opening.create"]);
        if payment_enabled {
            capabilities.extend(["instruction.create", "instruction.retry"]);
        }
    }
    if actor.has("approver") {
        capabilities.extend([
            "instruction.reject",
            "instruction.confirm",
            "settlement.review",
            "payee.verify",
            "opening.approve",
        ]);
        if payment_enabled {
            capabilities.push("instruction.approve");
        }
    }
    if actor.has("allocator") {
        capabilities.extend(["allocation.create", "allocation.reverse"]);
    }
    if actor.has("reconciler") {
        capabilities.extend([
            "reconciliation.read",
            "reconciliation.resolve",
            "settlement.review",
        ]);
    }
    if actor.roles.iter().any(|r| r != "admin") {
        capabilities.extend([
            "open_item.read",
            "settlement.read",
            "instruction.read",
            "allocation.read",
        ]);
    }
    let channel = actor.has("reconciler") || actor.has("approver");
    json!({"org_id":actor.org,"member_id":actor.id,"roles":actor.roles,"capabilities":capabilities,
           "field_access":{"channel_status":channel,"refund_balance":actor.has("reconciler")},"read_at":chrono::Utc::now()})
}

#[cfg(test)]
#[test]
fn online_instruction_capabilities_follow_the_service_mode() {
    let actor = Actor {
        org: Uuid::nil(),
        id: Uuid::nil(),
        roles: vec!["cashier".into(), "approver".into()],
    };
    for enabled in [false, true] {
        let permissions = access(&actor, enabled);
        let capabilities = permissions["capabilities"].as_array().unwrap();
        for action in [
            "instruction.create",
            "instruction.approve",
            "instruction.retry",
        ] {
            assert_eq!(capabilities.contains(&json!(action)), enabled);
        }
        assert!(capabilities.contains(&json!("settlement.create")));
        assert!(capabilities.contains(&json!("settlement.review")));
    }
}

pub async fn target_ref(conn: &mut PgConnection, actor: &Actor, target: Uuid) -> Result<Value> {
    actor.require(&["admin"])?;
    let row = member(conn, actor.org, target).await?;
    if !row.enabled {
        return Err(Error::missing());
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO finance_target_ref (id,org_id,caller_id,target_id,expires_at)
        VALUES ($1,$2,$3,$4,now()+interval '5 minutes')",
    )
    .bind(id)
    .bind(actor.org)
    .bind(actor.id)
    .bind(target)
    .execute(&mut *conn)
    .await?;
    audit(
        conn,
        actor.org,
        Some(actor.id),
        "member.target_ref",
        Some(target),
        json!({}),
    )
    .await?;
    Ok(json!({"target_ref":format!("finance-server:{id}")}))
}

pub async fn validate_ref(
    app: &App,
    req: directory::ValidateTargetRefRequest,
) -> Result<directory::ValidateTargetRefResponse> {
    let invisible = || directory::ValidateTargetRefResponse {
        visible: false,
        issuer: String::new(),
        subject: String::new(),
    };
    if req.audience != "account-mcp" {
        return Ok(invisible());
    }
    let (Ok(org), Some(id)) = (
        Uuid::parse_str(&req.org_id),
        req.target_ref
            .strip_prefix("finance-server:")
            .and_then(|v| Uuid::parse_str(v).ok()),
    ) else {
        return Ok(invisible());
    };
    let mut conn = app.db.acquire().await?;
    let identity = Identity {
        issuer: req.caller_issuer,
        subject: req.caller_subject,
        org_scope: Some(org),
        scopes: Vec::new(),
        actor: String::new(),
    };
    let caller = match auth::actor(&mut conn, &identity, org, false).await {
        Ok(actor) if actor.has("admin") => actor,
        Ok(_) => return Ok(invisible()),
        Err(error) if error.status.is_client_error() => return Ok(invisible()),
        Err(error) => return Err(error),
    };
    let target: Option<(String, String)> = sqlx::query_as(
        "SELECT m.issuer,m.subject FROM finance_target_ref r
        JOIN finance_member m ON m.org_id=r.org_id AND m.id=r.target_id AND m.enabled
        WHERE r.id=$1 AND r.org_id=$2 AND r.caller_id=$3 AND r.expires_at>now()",
    )
    .bind(id)
    .bind(org)
    .bind(caller.id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match target {
        Some((issuer, subject)) => directory::ValidateTargetRefResponse {
            visible: true,
            issuer,
            subject,
        },
        None => invisible(),
    })
}
