//! HTTP reads authorize against a read-only snapshot. Mutations use the
//! application Command to check permissions and lock the authorizing rows.

use super::{App, Error, RequestIds, selected_org};
use axum::http::HeaderMap;
use psi_application::command::{Command, Error as CommandError};
use psi_grpc::User;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

async fn read_snapshot(app: &App) -> Result<Transaction<'_, Postgres>, Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

impl From<CommandError> for Error {
    fn from(err: CommandError) -> Self {
        match err {
            CommandError::ReversalDependency(refs) => Self::ReversalDependency(refs),
            CommandError::AlreadyReversed(id) => Self::AlreadyReversed(id),
            CommandError::CommandReceiptExpired => Self::CommandReceiptExpired,
            CommandError::ReportExpired => Self::ReportExpired,
            CommandError::ReportRange => Self::ReportRange,
            CommandError::RateLimited => Self::RateLimited,
            CommandError::RecallIncomplete => Self::RecallIncomplete,
            CommandError::RecallEvidenceChanged => Self::RecallEvidenceChanged,
            CommandError::ReturnExceeded => Self::ReturnExceeded,
            CommandError::Insufficient => Self::Insufficient,
            CommandError::ReservationMismatch => Self::ReservationMismatch,
            CommandError::LotRecalled(line, lot) => Self::LotRecalled(line, lot),
            CommandError::LotExpired(line, lot) => Self::LotExpired(line, lot),
            CommandError::Frozen => Self::Frozen,
            CommandError::ReceiptFrozen(lines) => Self::ReceiptFrozen(lines),
            CommandError::InspectionQtyExceeded => Self::InspectionQtyExceeded,
            CommandError::InspectionTimeInFuture => Self::InspectionTimeInFuture,
            CommandError::SerialConflict => Self::SerialConflict,
            CommandError::Invalid => Self::Semantic,
            CommandError::Denied => Self::Denied,
            CommandError::MemberVersion(v) => Self::MemberVersion(v),
            CommandError::MemberExists => Self::MemberExists,
            CommandError::SubjectUnavailable => Self::Unavailable,
            CommandError::Hidden => Self::Hidden,
            CommandError::WarehouseScopeUnavailable => Self::WarehouseScopeUnavailable,
            CommandError::Conflict => Self::Conflict,
            CommandError::Version => Self::Version,
            CommandError::State => Self::State,
            CommandError::CatalogCodeDuplicate => Self::CatalogCodeDuplicate,
            CommandError::CatalogStructureLocked => Self::CatalogStructureLocked,
            CommandError::WarehouseInUse => Self::WarehouseInUse,
            CommandError::WarehouseTimezoneInvalid => Self::WarehouseTimezoneInvalid,
            CommandError::Database(err) => err.into(),
        }
    }
}

pub(super) fn command<'a>(
    headers: &'a HeaderMap,
    user: &'a User,
    ids: &'a RequestIds,
) -> Result<Command<'a>, Error> {
    let key = headers
        .get("idempotency-key")
        .and_then(|s| s.to_str().ok())
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or(Error::Invalid)?;
    Ok(Command {
        org: selected_org(headers, user)?,
        subject: user.sub,
        issuer: &user.iss,
        key,
        request_id: &ids.id,
        correlation_id: ids.correlation.as_deref(),
    })
}

pub(super) async fn reader<'a>(
    app: &'a App,
    user: &User,
    org: Uuid,
    roles: &[&str],
) -> Result<(Transaction<'a, Postgres>, Uuid), Error> {
    let mut tx = read_snapshot(app).await?;
    let member = sqlx::query_scalar(
        "SELECT m.id FROM member m WHERE m.org_id=$1 AND m.issuer=$2 AND m.subject=$3 AND m.enabled
        AND EXISTS(SELECT 1 FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id)
          AND r.role_code=ANY($4))",
    )
    .bind(org)
    .bind(&user.iss)
    .bind(user.sub.to_string())
    .bind(roles)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Denied)?;
    Ok((tx, member))
}

pub(super) async fn processing_history(
    db: &mut PgConnection,
    org: Uuid,
    document: Uuid,
    viewer: Uuid,
    resource: &str,
    actions: &[&str],
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'action', action, 'actor_member_id', actor_ref,
            'actor_is_self', actor_ref = $4, 'occurred_at', occurred_at, 'request_id', request_id)
        FROM audit_event
        WHERE org_id=$1 AND resource_type=$2 AND resource_id=$3
          AND action=ANY($5) AND result='succeeded'
        ORDER BY occurred_at, id",
    )
    .bind(org)
    .bind(resource)
    .bind(document)
    .bind(viewer.to_string())
    .bind(actions)
    .fetch_all(db)
    .await?)
}

pub(super) async fn catalog_reader<'a>(
    app: &'a App,
    user: &User,
    org: Uuid,
    allow_maintainer: bool,
) -> Result<(Transaction<'a, Postgres>, Uuid), Error> {
    let mut tx = read_snapshot(app).await?;
    let member=sqlx::query_scalar("SELECT m.id FROM member m WHERE m.issuer=$1 AND m.subject=$2 AND m.org_id=$3 AND m.enabled
        AND (EXISTS (SELECT 1 FROM member_role r WHERE r.org_id=m.org_id AND r.member_id=m.id AND r.role_code <> 'enterprise_admin') OR ($4 AND EXISTS(SELECT FROM member_capability c WHERE c.org_id=m.org_id AND c.member_id=m.id AND c.capability='catalog.manage')))")
        .bind(&user.iss).bind(user.sub.to_string()).bind(org).bind(allow_maintainer).fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    Ok((tx, member))
}
