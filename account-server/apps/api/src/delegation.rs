use crate::{App, client, token};
use account_identity::{is_token, random_token, sha256};
use account_storage::{Audit, lock_session, now};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, PgConnection};
use std::collections::BTreeSet;
use tonic::Status;
use uuid::Uuid;

pub const WORKER: &str = "agent-worker";
pub const GATEWAY: &str = "agent-gateway";
pub const ROOT: &str = "agent-api";
pub const FIRST_TARGET: &str = "agent-mcp";
pub const TARGETS: [&str; 4] = ["account-mcp", "psi-mcp", "finance-mcp", "payment-mcp"];

pub fn target_scopes(audience: &str) -> &'static [&'static str] {
    match audience {
        "account-mcp" => &["account.self.read", "account.directory.read"],
        "psi-mcp" => &[
            "psi.inventory.read",
            "psi.lot.read",
            "psi.order.read",
            "psi.member.read",
        ],
        "finance-mcp" => &[
            "finance.items.read",
            "finance.allocations.read",
            "finance.instructions.read",
            "finance.differences.read",
            "finance.member.read",
        ],
        "payment-mcp" => &[
            "payment.operations.read",
            "payment.refunds.read",
            "payment.differences.read",
        ],
        _ => &[],
    }
}

pub fn read_scope(scope: &str) -> bool {
    TARGETS
        .iter()
        .any(|target| target_scopes(target).contains(&scope))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct Edge {
    actor_client: String,
    source_aud: String,
    pub target_aud: String,
    version: i64,
    allowed_scopes: Vec<String>,
}

/// Return a complete path for each selected tool scope and snapshot every permitted edge used by the plan.
async fn lock_registrations(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("select pg_advisory_xact_lock_shared(82751244)")
        .execute(db)
        .await?;
    Ok(())
}

pub async fn plan(db: &mut PgConnection, scopes: &[String]) -> sqlx::Result<Option<Vec<Edge>>> {
    lock_registrations(db).await?;
    let mut rows: Vec<Edge> = sqlx::query_as("select e.actor_client,e.source_aud,e.target_aud,e.version,e.allowed_scopes
        from delegation_edge e join oauth_client c on c.client_id=e.actor_client
        join client_audience ca on ca.client_id=e.actor_client and ca.audience=e.target_aud
        where c.enabled and ca.enabled and e.enabled order by e.actor_client,e.source_aud,e.target_aud")
        .fetch_all(db).await?;
    let selected: Vec<&str> = scopes
        .iter()
        .map(String::as_str)
        .filter(|scope| read_scope(scope))
        .collect();
    let first = rows.iter().find(|edge| edge.actor_client == WORKER);
    if selected.is_empty()
        || !first.is_some_and(|edge| {
            selected
                .iter()
                .all(|scope| edge.allowed_scopes.iter().any(|s| s == scope))
        })
        || !selected.iter().all(|scope| {
            rows.iter().any(|edge| {
                edge.actor_client == GATEWAY
                    && target_scopes(&edge.target_aud).contains(scope)
                    && edge.allowed_scopes.iter().any(|s| s == scope)
            })
        })
    {
        return Ok(None);
    }
    rows.retain(|edge| {
        edge.actor_client == WORKER
            || selected.iter().any(|scope| {
                target_scopes(&edge.target_aud).contains(scope)
                    && edge.allowed_scopes.iter().any(|s| s == scope)
            })
    });
    Ok(Some(rows))
}

pub async fn attach(
    db: &mut PgConnection,
    grant: Uuid,
    org: Uuid,
    edges: &[Edge],
) -> sqlx::Result<()> {
    sqlx::query("insert into agent_grant_context(grant_id,org_id) values($1,$2)")
        .bind(grant)
        .bind(org)
        .execute(&mut *db)
        .await?;
    for edge in edges {
        sqlx::query("insert into agent_grant_edge(grant_id,actor_client,source_aud,target_aud,consented_version)
            values($1,$2,$3,$4,$5)")
            .bind(grant).bind(&edge.actor_client).bind(&edge.source_aud).bind(&edge.target_aud)
            .bind(edge.version).execute(&mut *db).await?;
    }
    Ok(())
}

pub async fn matches_grant(
    db: &mut PgConnection,
    grant: Uuid,
    edges: &[Edge],
) -> sqlx::Result<bool> {
    let approved: Vec<(String, String, String, i64)> = sqlx::query_as(
        "select actor_client,source_aud,target_aud,consented_version
         from agent_grant_edge where grant_id=$1",
    )
    .bind(grant)
    .fetch_all(db)
    .await?;
    Ok(edges.iter().all(|edge| {
        approved.iter().any(|(actor, source, target, version)| {
            actor == &edge.actor_client
                && source == &edge.source_aud
                && target == &edge.target_aud
                && version == &edge.version
        })
    }))
}

#[derive(FromRow)]
pub struct Active {
    pub id: Uuid,
    pub grant_id: Uuid,
    pub subject: Uuid,
    pub session_id: Uuid,
    pub org_id: Uuid,
    pub target_aud: String,
    pub actor_client: String,
    pub scopes: Vec<String>,
    pub expires_at: DateTime<Utc>,
}

pub async fn active(
    db: &mut PgConnection,
    token: &str,
    audience: &str,
) -> sqlx::Result<Option<Active>> {
    if !is_token(token) {
        return Ok(None);
    }
    // Check both hops and their live registrations in a single PostgreSQL snapshot.
    sqlx::query_as("select t.id,t.grant_id,t.actor_client,t.target_aud,t.scopes,t.expires_at,
        ctx.org_id,s.id as session_id,s.account_id as subject
        from delegated_token t
        join agent_grant_context ctx on ctx.grant_id=t.grant_id
        join oauth_grant g on g.id=t.grant_id join login_session s on s.id=g.session_id
        join account a on a.id=s.account_id
        join oauth_client c on c.client_id=g.client_id
        join client_audience ca on ca.client_id=g.client_id and ca.audience=g.audience
        where t.token_digest=$1 and t.target_aud=$2 and g.audience='agent-api'
            and a.status='active' and a.activated_at is not null and c.enabled and ca.enabled
            and not exists(select 1 from account_admin p where p.account_id=a.id and p.revoked_at is null and p.authority='platform')
            and g.revoked_at is null and s.revoked_at is null and s.expires_at>statement_timestamp()
            and (t.parent_id is null or exists(select 1 from delegated_token p
                where p.id=t.parent_id and p.grant_id=t.grant_id and p.parent_id is null
                    and p.target_aud=t.source_aud and p.scopes @> t.scopes))
            and not exists (
                select 1 from delegated_token x
                join agent_grant_edge approved on
                    (approved.grant_id,approved.actor_client,approved.source_aud,approved.target_aud)
                    =(x.grant_id,x.actor_client,x.source_aud,x.target_aud)
                join delegation_edge e on (e.actor_client,e.source_aud,e.target_aud)=(x.actor_client,x.source_aud,x.target_aud)
                join oauth_client wc on wc.client_id=e.actor_client
                join client_audience wa on wa.client_id=e.actor_client and wa.audience=e.target_aud
                where (x.id=t.id or x.id=t.parent_id)
                  and (x.revoked_at is not null or x.expires_at<=statement_timestamp() or not wc.enabled or not wa.enabled
                    or not e.enabled or e.version<>approved.consented_version or not e.allowed_scopes @> x.scopes))")
        .bind(sha256(token)).bind(audience).fetch_optional(db).await
}

pub async fn exchange(
    app: &App,
    actor: &str,
    subject: &str,
    audience: &str,
    raw_scopes: &[String],
    admission: Option<(&str, &crate::internal::rpc::AdmissionOperation)>,
) -> Result<(String, u32, Vec<String>), Status> {
    let source = match (actor, audience) {
        (WORKER, FIRST_TARGET) => ROOT,
        (GATEWAY, audience) if TARGETS.contains(&audience) => FIRST_TARGET,
        _ => return Err(Status::permission_denied("invalid_target")),
    };
    let scopes: BTreeSet<_> = raw_scopes.iter().cloned().collect();
    if scopes.is_empty()
        || scopes.len() > 32
        || scopes.len() != raw_scopes.len()
        || !scopes.iter().all(|scope| {
            read_scope(scope)
                && (audience == FIRST_TARGET || target_scopes(audience).contains(&scope.as_str()))
        })
    {
        return Err(Status::permission_denied("invalid_scope"));
    }
    let scopes: Vec<_> = scopes.into_iter().collect();
    let mut tx = app.db.begin().await.map_err(crate::internal::db_status)?;
    let invalid = || Status::unauthenticated("invalid subject token");
    let root_claim = if source == ROOT {
        Some(
            app.keys
                .verify_access(subject, &app.issuer, ROOT)
                .ok_or_else(invalid)?,
        )
    } else {
        None
    };
    let mut admission_limit = None;
    let (root, sid) = if let Some(claim) = &root_claim {
        match (&claim.cnf, admission) {
            (Some(_), Some((receipt, op))) => {
                admission_limit = Some(crate::dpop::admission_expiry(
                    app, receipt, op, subject, claim, &scopes,
                )?);
            }
            (None, None) => (),
            _ => return Err(invalid()),
        }
        (claim.grant_id, claim.sid)
    } else {
        if admission.is_some() {
            return Err(invalid());
        }
        let parent = active(&mut tx, subject, FIRST_TARGET)
            .await
            .map_err(crate::internal::db_status)?
            .ok_or_else(invalid)?;
        (parent.grant_id, parent.session_id)
    };
    let client_id: Option<String> =
        sqlx::query_scalar("select client_id from oauth_grant where id=$1")
            .bind(root)
            .fetch_optional(&mut *tx)
            .await
            .map_err(crate::internal::db_status)?;
    let client_id = client_id.ok_or_else(invalid)?;
    if !client::lookup(&mut tx, &client_id, client::Lock::Share)
        .await
        .map_err(crate::internal::db_status)?
        .is_some_and(|client| client.enabled)
        || !token::lock_audience(&mut tx, &client_id, ROOT)
            .await
            .map_err(crate::internal::failure_status)?
    {
        return Err(invalid());
    }

    // The operator takes the matching exclusive lock before changing an edge.
    lock_registrations(&mut tx)
        .await
        .map_err(crate::internal::db_status)?;

    let session = lock_session(&mut tx, sid)
        .await
        .map_err(crate::internal::db_status)?
        .ok_or_else(invalid)?;
    let root_scope: Option<Vec<String>> = sqlx::query_scalar(
        "select scopes from oauth_grant
        where id=$1 and session_id=$2 and audience='agent-api' and revoked_at is null for update",
    )
    .bind(root)
    .bind(sid)
    .fetch_optional(&mut *tx)
    .await
    .map_err(crate::internal::db_status)?;
    let root_scope = root_scope.ok_or_else(invalid)?;
    let upper: Option<Vec<String>> = sqlx::query_scalar(
        "select e.allowed_scopes from delegation_edge e
        join agent_grant_edge ap using(actor_client,source_aud,target_aud)
        join oauth_client c on c.client_id=e.actor_client
        join client_audience ca on ca.client_id=e.actor_client and ca.audience=e.target_aud
        where e.actor_client=$1 and e.source_aud=$2 and e.target_aud=$3 and ap.grant_id=$4
        and c.enabled and ca.enabled and e.enabled and e.version=ap.consented_version",
    )
    .bind(actor)
    .bind(source)
    .bind(audience)
    .bind(root)
    .fetch_optional(&mut *tx)
    .await
    .map_err(crate::internal::db_status)?;
    let upper = upper.ok_or_else(|| Status::permission_denied("invalid_target"))?;
    if !scopes
        .iter()
        .all(|scope| upper.contains(scope) && root_scope.contains(scope))
    {
        return Err(Status::permission_denied("invalid_scope"));
    }
    let (parent, external_expiry) = if let Some(claim) = &root_claim {
        if !token::active(&mut tx, claim)
            .await
            .map_err(crate::internal::failure_status)?
        {
            return Err(invalid());
        }
        let jwt_scopes: BTreeSet<_> = claim.scope.split_ascii_whitespace().collect();
        if !scopes
            .iter()
            .all(|scope| jwt_scopes.contains(scope.as_str()))
        {
            return Err(Status::permission_denied("invalid_scope"));
        }
        (
            None,
            DateTime::from_timestamp(claim.exp, 0).ok_or_else(invalid)?,
        )
    } else {
        let parent = active(&mut tx, subject, FIRST_TARGET)
            .await
            .map_err(crate::internal::db_status)?
            .ok_or_else(invalid)?;
        if parent.actor_client != WORKER || parent.grant_id != root {
            return Err(invalid());
        }
        if !scopes.iter().all(|scope| parent.scopes.contains(scope)) {
            return Err(Status::permission_denied("invalid_scope"));
        }
        (Some(parent.id), parent.expires_at)
    };
    let clock = now(&mut tx).await.map_err(crate::internal::db_status)?;
    let expiry = (clock + Duration::seconds(120))
        .min(admission_limit.unwrap_or(external_expiry))
        .min(external_expiry)
        .min(session.expires_at);
    let ttl = expiry.signed_duration_since(clock).num_seconds();
    if ttl < 1 {
        return Err(invalid());
    }
    let plain = random_token();
    sqlx::query("insert into delegated_token
        (id,token_digest,grant_id,parent_id,actor_client,source_aud,target_aud,scopes,issued_at,expires_at)
        values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(Uuid::now_v7()).bind(sha256(&plain)).bind(root).bind(parent).bind(actor).bind(source)
        .bind(audience).bind(&scopes).bind(clock).bind(expiry).execute(&mut *tx).await.map_err(crate::internal::db_status)?;
    tx.commit().await.map_err(crate::internal::db_status)?;
    Ok((plain, ttl as u32, scopes))
}

pub async fn revoke(app: &App, actor: &str, plain: &str) -> Result<(), Status> {
    if !is_token(plain) {
        return Ok(());
    }
    let mut tx = app.db.begin().await.map_err(crate::internal::db_status)?;
    let row: Option<(Uuid, Uuid)> = sqlx::query_as(
        "select t.id,g.session_id
        from delegated_token t join oauth_grant g on g.id=t.grant_id
        where t.token_digest=$1 and t.actor_client=$2 and t.revoked_at is null",
    )
    .bind(sha256(plain))
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(crate::internal::db_status)?;
    if let Some((id, sid)) = row
        && let Some(session) = lock_session(&mut tx, sid)
            .await
            .map_err(crate::internal::db_status)?
    {
        let updated = sqlx::query(
            "update delegated_token set revoked_at=clock_timestamp()
            where id=$1 and revoked_at is null",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(crate::internal::db_status)?;
        if updated.rows_affected() > 0 {
            let id = id.to_string();
            let mut audit = Audit::new("token_revoke", None, Some(session.account_id));
            audit.target = Some(("delegated_token", &id));
            audit.detail = json!({"actor":actor});
            audit
                .insert(&mut tx)
                .await
                .map_err(crate::internal::db_status)?;
        }
    }
    tx.commit().await.map_err(crate::internal::db_status)?;
    Ok(())
}
