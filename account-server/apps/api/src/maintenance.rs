use crate::shutdown;
use anyhow::Result;
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

pub async fn run(db: &PgPool, repeat: bool) -> Result<()> {
    if !repeat {
        clean_transient(db).await?;
        return maintain(db).await;
    }
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    let mut hourly = tokio::time::interval(Duration::from_secs(3600));
    let mut transient = tokio::time::interval(Duration::from_secs(60));
    hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    transient.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // Maintenance jobs use the same single-connection pool, serially.
        let result = tokio::select! {
            _ = &mut shutdown => return Ok(()),
            _ = hourly.tick() => maintain(db).await,
            _ = transient.tick() => clean_transient(db).await,
        };
        if let Err(error) = result {
            tracing::warn!(state=?error.downcast_ref::<sqlx::Error>().and_then(|e|e.as_database_error())
                .and_then(|e|e.code()),"account maintenance failed");
        }
    }
}

const TICKET_BATCH: i64 = 250;
const MARK_EXPIRED: &str = "update delegated_token set revoked_at=expires_at where id in (
    select id from delegated_token where revoked_at is null and expires_at<=statement_timestamp()
    order by expires_at,id limit $1 for update skip locked)";
const DELETE_OLD: &str = "delete from delegated_token where id in (
    select t.id from delegated_token t where t.expires_at<statement_timestamp()-interval '7 days'
    and not exists(select 1 from delegated_token child where child.grant_id=t.grant_id and child.parent_id=t.id)
    order by t.expires_at,t.id limit $1 for update of t skip locked)";

async fn clean_tickets(db: &PgPool) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut marked = 0;
    let mut deleted = 0;
    let mut proofs = 0;
    loop {
        let expired = sqlx::query(MARK_EXPIRED)
            .bind(TICKET_BATCH)
            .execute(db)
            .await?
            .rows_affected();
        let expired_proofs = sqlx::query(
            "delete from token_dpop_replay where (jkt,jti_digest) in
            (select jkt,jti_digest from token_dpop_replay where expires_at < statement_timestamp()
             order by expires_at limit $1)",
        )
        .bind(TICKET_BATCH)
        .execute(db)
        .await?
        .rows_affected();
        proofs += expired_proofs;
        marked += expired;
        let old = sqlx::query(DELETE_OLD)
            .bind(TICKET_BATCH)
            .execute(db)
            .await?
            .rows_affected();
        deleted += old;
        // Even a partial delete can make parents eligible in the next transaction.
        if (old == 0 && expired < TICKET_BATCH as u64 && expired_proofs < TICKET_BATCH as u64)
            || tokio::time::Instant::now() >= deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Bound the monitoring query too. 1001 means at least 1001 overdue rows.
    let overdue: i64 = sqlx::query_scalar(
        "select count(*) from (select 1 from delegated_token
        where expires_at<statement_timestamp()-interval '7 days' limit 1001) overdue",
    )
    .fetch_one(db)
    .await?;
    tracing::info!(
        marked,
        deleted,
        proofs,
        overdue_capped_at_1001 = overdue,
        "delegation ticket maintenance finished"
    );
    Ok(())
}

async fn clean_transient(db: &PgPool) -> Result<()> {
    let interactions = sqlx::query(
        "delete from oidc_browser_interaction where interaction_digest in (
            select interaction_digest from oidc_browser_interaction
            where expires_at<statement_timestamp()-interval '1 day'
            order by expires_at limit 1000 for update skip locked)",
    )
    .execute(db)
    .await;
    let tickets = clean_tickets(db).await;
    let interactions = interactions?.rows_affected();
    if interactions == 1000 {
        tracing::warn!(
            interactions,
            "expired browser interaction cleanup reached its batch limit"
        );
    }
    tickets
}

async fn maintain(db: &PgPool) -> Result<()> {
    sqlx::query("select prepare_audit_partitions()")
        .execute(db)
        .await?;
    let mut total = 0;
    // Batches keep the lock duration and WAL generated per statement bounded.
    for sql in [

        "update login_session set revoked_at=expires_at where id in (
            select id from login_session where revoked_at is null and expires_at<=clock_timestamp()
            order by expires_at,id limit 250 for update skip locked)",
        "update oauth_grant set revoked_at=clock_timestamp() where id in (
            select g.id from oauth_grant g join login_session s on s.id=g.session_id
            where g.revoked_at is null and s.revoked_at is not null order by g.id limit 250 for update of g skip locked)",
        "update activation_ticket set revoked_at=expires_at where token_digest in (
            select token_digest from activation_ticket where consumed_at is null and revoked_at is null
            and expires_at<=clock_timestamp() order by expires_at,token_digest limit 250 for update skip locked)",
        "update account_ticket_delivery d set status='discarded',sealed_payload=null,lease_id=null,lease_until=null
            where d.id in (select d0.id from account_ticket_delivery d0 join activation_ticket t on t.token_digest=d0.ticket_digest
            where d0.status in ('pending','failed') and (t.revoked_at is not null or t.consumed_at is not null
                or t.expires_at<=clock_timestamp()) order by d0.id limit 250 for update of d0 skip locked)",
        "delete from account_ticket_delivery where id in (
            select id from account_ticket_delivery where status in ('delivered','discarded')
            and created_at<clock_timestamp()-interval '90 days' order by created_at,id limit 250 for update skip locked)",
        "delete from activation_ticket t where t.token_digest in (
            select t0.token_digest from activation_ticket t0 where (t0.revoked_at is not null or t0.consumed_at is not null)
            and t0.expires_at<clock_timestamp()-interval '90 days'
            and not exists (select 1 from account_ticket_delivery d where d.ticket_digest=t0.token_digest)
            order by t0.expires_at,t0.token_digest limit 250 for update of t0 skip locked)",
        "delete from login_rate_window where (window_started_at,dimension,key_digest) in (
            select window_started_at,dimension,key_digest from login_rate_window
            where window_started_at<clock_timestamp()-interval '2 days'
            order by window_started_at,dimension,key_digest limit 250)",
        "delete from internal_rate_window where (window_started_at,dimension,key_digest) in (
            select window_started_at,dimension,key_digest from internal_rate_window
            where window_started_at<clock_timestamp()-interval '2 minutes'
            order by window_started_at,dimension,key_digest limit 250)",
        "delete from admin_command where (actor_id,operation,idem_key) in (
            select actor_id,operation,idem_key from admin_command where created_at<clock_timestamp()-interval '30 days'
            order by created_at,actor_id,operation,idem_key limit 250)",
        "delete from authorization_code where code_digest in (
            select c.code_digest from authorization_code c join oauth_grant g on g.id=c.grant_id
            where c.expires_at<clock_timestamp()-interval '30 days' and (c.used_at is null or g.revoked_at is not null)
            order by c.expires_at,c.code_digest limit 250)",
        "update oauth_client set previous_secret_hash=null,previous_secret_expires_at=null
            where previous_secret_expires_at<=clock_timestamp()",
    ] {
        total += sqlx::query(sql).execute(db).await?.rows_affected();
    }

    let mut tx = db.begin().await?;
    let sessions: Vec<Uuid> = sqlx::query_scalar("select id from login_session where revoked_at is not null
        and least(revoked_at,expires_at)<clock_timestamp()-interval '30 days'
        and not exists(select 1 from oidc_browser_interaction i where i.session_id=login_session.id)
        and not exists(select 1 from oauth_grant g join delegated_token t on t.grant_id=g.id where g.session_id=login_session.id)
        order by id limit 100 for update skip locked").fetch_all(&mut *tx).await?;
    if !sessions.is_empty() {
        let grants: Vec<Uuid> = sqlx::query_scalar(
            "select id from oauth_grant where session_id=any($1) order by id for update",
        )
        .bind(&sessions)
        .fetch_all(&mut *tx)
        .await?;
        for sql in [
            "delete from agent_grant_edge where grant_id=any($1)",
            "delete from agent_grant_context where grant_id=any($1)",
            "delete from refresh_token where grant_id=any($1)",
            "delete from authorization_code where grant_id=any($1)",
            "delete from oauth_grant where id=any($1)",
        ] {
            total += sqlx::query(sql)
                .bind(&grants)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        total += sqlx::query("delete from login_session where id=any($1)")
            .bind(&sessions)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    tracing::info!(rows = total, "account maintenance finished");
    Ok(())
}
