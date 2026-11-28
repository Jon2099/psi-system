use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

#[derive(FromRow, Serialize)]
pub struct Account {
    #[serde(rename = "sub")]
    pub id: Uuid,
    pub login_name: String,
    pub status: String,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub activated_at: Option<DateTime<Utc>>,
}

pub async fn account(tx: &mut PgConnection, id: Uuid, lock: bool) -> sqlx::Result<Option<Account>> {
    let suffix = if lock { " for update" } else { "" };
    sqlx::query_as(&format!(
        "select id,login_name,status,version,created_at,activated_at from account where id=$1{suffix}"
    ))
    .bind(id)
    .fetch_optional(tx)
    .await
}

#[derive(Clone, FromRow)]
pub struct Session {
    pub id: Uuid,
    pub account_id: Uuid,
    pub authenticated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

const SESSION: &str = "select s.id,s.account_id,s.authenticated_at,s.expires_at
    from login_session s join account a on a.id=s.account_id
    where s.revoked_at is null and s.expires_at>clock_timestamp()
    and a.status='active' and a.activated_at is not null";

pub async fn cookie_session(tx: &mut PgConnection, digest: &[u8]) -> sqlx::Result<Option<Session>> {
    sqlx::query_as(&format!("{SESSION} and s.cookie_digest=$1"))
        .bind(digest)
        .fetch_optional(tx)
        .await
}

pub async fn lock_session(tx: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Session>> {
    let owner: Option<Uuid> = sqlx::query_scalar(
        "select a.id from account a join login_session s on s.account_id=a.id where s.id=$1 for update of a",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if owner.is_none() {
        return Ok(None);
    }
    sqlx::query_as(&format!("{SESSION} and s.id=$1 for update of s"))
        .bind(id)
        .fetch_optional(tx)
        .await
}

pub async fn revoke_sessions(
    tx: &mut PgConnection,
    account: Uuid,
    include: Option<Uuid>,
    preserve: Option<Uuid>,
) -> sqlx::Result<()> {
    sqlx::query(
        "with sessions as (
            update login_session set revoked_at=clock_timestamp()
            where account_id=$1 and revoked_at is null
              and ($2::uuid is null or id=$2) and ($3::uuid is null or id<>$3)
            returning id
        )
        update oauth_grant set revoked_at=clock_timestamp()
        where session_id in (select id from sessions) and revoked_at is null",
    )
    .bind(account)
    .bind(include)
    .bind(preserve)
    .execute(tx)
    .await?;
    Ok(())
}

pub async fn now(tx: &mut PgConnection) -> sqlx::Result<DateTime<Utc>> {
    sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(tx)
        .await
}

#[derive(Default)]
pub struct AuditRequest {
    pub request_id: Option<String>,
    pub correlation_id: Option<String>,
    pub source_ref: Option<String>,
}

tokio::task_local! {
    static AUDIT_REQUEST: AuditRequest;
}

pub async fn with_audit_request<T>(
    request: AuditRequest,
    work: impl std::future::Future<Output = T>,
) -> T {
    AUDIT_REQUEST.scope(request, work).await
}

pub struct Audit<'a> {
    pub action: &'a str,
    pub actor: Option<Uuid>,
    pub subject: Option<Uuid>,
    pub target: Option<(&'a str, &'a str)>,
    pub reason: Option<&'a str>,
    pub detail: Value,
    pub outcome: &'a str,
}

impl<'a> Audit<'a> {
    pub fn new(action: &'a str, actor: Option<Uuid>, subject: Option<Uuid>) -> Self {
        Self {
            action,
            actor,
            subject,
            target: None,
            reason: None,
            detail: serde_json::json!({}),
            outcome: "success",
        }
    }

    pub async fn insert(self, tx: &mut PgConnection) -> sqlx::Result<()> {
        let mut reason = self.reason;
        if let Some(text) = reason {
            let names: Vec<String> =
                sqlx::query_scalar("select login_key from account where id=$1 or id=$2")
                    .bind(self.actor)
                    .bind(self.subject)
                    .fetch_all(&mut *tx)
                    .await?;
            reason = Some(names.iter().fold(text, |text, name| {
                account_identity::redact_login_name(text, name)
            }));
        }
        let (kind, id) = self.target.unzip();
        let (request_id, correlation_id, source_ref) = AUDIT_REQUEST
            .try_with(|request| {
                (
                    request.request_id.clone(),
                    request.correlation_id.clone(),
                    request.source_ref.clone(),
                )
            })
            .unwrap_or_default();
        sqlx::query(
            "insert into identity_audit
            (action,actor_id,subject_id,target_kind,target_id,reason,detail,outcome,request_id,correlation_id,source_ref)
            values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        )
        .bind(self.action)
        .bind(self.actor)
        .bind(self.subject)
        .bind(kind)
        .bind(id)
        .bind(reason)
        .bind(self.detail)
        .bind(self.outcome)
        .bind(request_id)
        .bind(correlation_id)
        .bind(source_ref)
        .execute(tx)
        .await?;
        Ok(())
    }
}
