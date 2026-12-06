use crate::{
    App, account,
    error::{Error, Result},
};
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use tonic::transport::Channel;
use uuid::Uuid;

pub const ROLES: [&str; 6] = [
    "admin",
    "allocator",
    "approver",
    "cashier",
    "reconciler",
    "viewer",
];

#[derive(Clone)]
pub struct Identity {
    pub issuer: String,
    pub subject: String,
    pub org_scope: Option<Uuid>,
    pub scopes: Vec<String>,
    pub actor: String,
}

#[derive(Clone)]
pub struct Actor {
    pub org: Uuid,
    pub id: Uuid,
    pub roles: Vec<String>,
}

impl Actor {
    pub fn has(&self, role: &str) -> bool {
        self.roles.iter().any(|r| r == role)
    }

    pub fn require(&self, allowed: &[&str]) -> Result<()> {
        if allowed.is_empty() || allowed.iter().any(|role| self.has(role)) {
            Ok(())
        } else {
            Err(Error::forbidden())
        }
    }
}

pub fn digest(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

pub fn org_header(headers: &HeaderMap) -> Result<Uuid> {
    headers
        .get("x-org-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        .filter(|id| !id.is_nil())
        .ok_or_else(|| Error::bad("ORG_ID_REQUIRED"))
}

pub async fn authenticate(app: &App, headers: &HeaderMap, audience: &str) -> Result<Identity> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty() && v.len() <= 8192)
        .ok_or_else(Error::auth)?;
    if let Some(channel) = &app.account {
        let response = account::token_service_client::TokenServiceClient::new(channel.clone())
            .introspect(account::IntrospectRequest {
                token: token.into(),
            })
            .await
            .map_err(|status| match status.code() {
                tonic::Code::Unauthenticated | tonic::Code::PermissionDenied => Error::auth(),
                _ => Error::unavailable("ACCOUNT_UNAVAILABLE"),
            })?
            .into_inner();
        if !response.active
            || response.token_type != "Bearer"
            || response.cnf_jkt.is_some()
            || response.audience != audience
            || response.issuer.is_empty()
            || response.subject.is_empty()
        {
            return Err(Error::auth());
        }
        let org_scope = if response.org_id.is_empty() {
            None
        } else {
            Some(Uuid::parse_str(&response.org_id).map_err(|_| Error::auth())?)
        };
        return Ok(Identity {
            issuer: response.issuer,
            subject: response.subject,
            org_scope,
            scopes: response.scopes,
            actor: response.actor,
        });
    }
    if !app.simulation || audience != "finance-api" {
        return Err(Error::auth());
    }
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT org_id, subject FROM finance_demo_credential WHERE token_hash=$1")
            .bind(digest(token.as_bytes()))
            .fetch_optional(&app.db)
            .await?;
    let (org, subject) = row.ok_or_else(Error::auth)?;
    Ok(Identity {
        issuer: "urn:psi:finance-demo".into(),
        subject,
        org_scope: Some(org),
        scopes: Vec::new(),
        actor: String::new(),
    })
}

pub async fn actor(
    conn: &mut PgConnection,
    identity: &Identity,
    org: Uuid,
    lock: bool,
) -> Result<Actor> {
    if identity.org_scope.is_some_and(|scope| scope != org) {
        return Err(Error::forbidden());
    }
    let query = if lock {
        "SELECT id FROM finance_member WHERE org_id=$1 AND issuer=$2 AND subject=$3 AND enabled FOR SHARE"
    } else {
        "SELECT id FROM finance_member WHERE org_id=$1 AND issuer=$2 AND subject=$3 AND enabled"
    };
    let id: Uuid = sqlx::query_scalar(query)
        .bind(org)
        .bind(&identity.issuer)
        .bind(&identity.subject)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(Error::forbidden)?;
    let roles = sqlx::query_scalar(
        "SELECT role FROM finance_role WHERE org_id=$1 AND member_id=$2 ORDER BY role",
    )
    .bind(org)
    .bind(id)
    .fetch_all(conn)
    .await?;
    let actor = Actor { org, id, roles };
    if actor.roles.is_empty() {
        return Err(Error::forbidden());
    }
    Ok(actor)
}

pub async fn verify_subject(
    account: Option<&Channel>,
    org: Uuid,
    issuer: &str,
    subject: Uuid,
) -> Result<()> {
    let channel = account.ok_or_else(|| Error::unavailable("ACCOUNT_UNAVAILABLE"))?;
    let response = account::subject_directory_service_client::SubjectDirectoryServiceClient::new(
        channel.clone(),
    )
    .validate_member_subject(account::ValidateMemberSubjectRequest {
        issuer: issuer.into(),
        subject: subject.to_string(),
        org_id: org.to_string(),
        request_id: Uuid::now_v7().to_string(),
    })
    .await
    .map_err(|_| Error::unavailable("ACCOUNT_UNAVAILABLE"))?
    .into_inner();
    if !response.eligible {
        return Err(Error::invalid("SUBJECT_NOT_ELIGIBLE"));
    }
    Ok(())
}

pub async fn advisory(conn: &mut PgConnection, key: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn bootstrap(
    db: &PgPool,
    org: Uuid,
    issuer: &str,
    subject: &str,
    roles: &[&str],
) -> Result<Uuid> {
    let mut tx = db.begin().await?;
    advisory(&mut tx, &format!("finance-members:{org}")).await?;
    let id = Uuid::now_v7();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO finance_member (org_id,id,issuer,subject) VALUES ($1,$2,$3,$4)
         ON CONFLICT (org_id,issuer,subject) DO NOTHING RETURNING id",
    )
    .bind(org)
    .bind(id)
    .bind(issuer)
    .bind(subject)
    .fetch_optional(&mut *tx)
    .await?;
    if inserted.is_none() {
        return Err(Error::conflict("MEMBER_ALREADY_EXISTS"));
    }
    for role in roles {
        sqlx::query("INSERT INTO finance_role (org_id,member_id,role) VALUES ($1,$2,$3)")
            .bind(org)
            .bind(id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    crate::audit(&mut tx, org, None, "member.create", Some(id),
        serde_json::json!({"reason":"bootstrap","after":{"roles":roles,"enabled":true,"version":1}})).await?;
    tx.commit().await?;
    Ok(id)
}
