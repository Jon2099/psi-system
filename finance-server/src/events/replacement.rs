use super::{Envelope, Trade, advisory};
use crate::error::{Error, Result};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn lock(db: &mut PgConnection, env: &Envelope, trade: &Trade) -> Result<()> {
    let mut keys = vec![env.aggregate_id];
    if let Some(original) = trade.supersedes_posting_id {
        keys.push(original);
    }
    keys.sort_unstable();
    keys.dedup();
    for id in keys {
        advisory(db, &format!("trade:{}:{id}", env.org_id)).await?;
    }
    Ok(())
}

async fn predecessor(db: &mut PgConnection, env: &Envelope) -> Result<Option<(Uuid, i64, Uuid)>> {
    Ok(sqlx::query_as("SELECT original_posting_id,original_version,rejected_event_id FROM finance_trade_replacement
        WHERE org_id=$1 AND replacement_posting_id=$2").bind(env.org_id).bind(env.aggregate_id).fetch_optional(db).await?)
}

pub(super) async fn register(db: &mut PgConnection, env: &Envelope, trade: &Trade) -> Result<()> {
    let mismatch = || Error::conflict("TRADE_ORIGINAL_MISMATCH");
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM finance_trade_replacement WHERE org_id=$1 AND original_posting_id=$2)")
        .bind(env.org_id).bind(env.aggregate_id).fetch_one(&mut *db).await? {
        return Err(Error::conflict("TRADE_ALREADY_REPLACED"));
    }
    if let Some((original, v, r)) = predecessor(db, env).await? {
        if trade.supersedes_posting_id != Some(original)
            || trade.supersedes_version.is_some_and(|x| x != v)
            || trade.supersedes_rejection_id.is_some_and(|x| x != r)
        {
            return Err(mismatch());
        }
        return Ok(());
    }
    let Some(original) = trade.supersedes_posting_id else {
        if trade.supersedes_version.is_some() || trade.supersedes_rejection_id.is_some() {
            return Err(mismatch());
        }
        return Ok(());
    };
    if original == env.aggregate_id || original.is_nil() || env.aggregate_version != 1 {
        return Err(mismatch());
    }
    let (v, r): (i64, Uuid) =
        sqlx::query_as("SELECT version,rejection FROM finance_current_rejection($1,$2)")
            .bind(env.org_id)
            .bind(original)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(mismatch)?;
    if trade.supersedes_version.is_some_and(|x| x != v)
        || trade.supersedes_rejection_id.is_some_and(|x| x != r)
    {
        return Err(mismatch());
    }
    let created=sqlx::query("INSERT INTO finance_trade_replacement(org_id,original_posting_id,replacement_posting_id,original_version,rejected_event_id)
        VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING").bind(env.org_id).bind(original).bind(env.aggregate_id).bind(v).bind(r).execute(db).await?;
    if created.rows_affected() != 1 {
        return Err(mismatch());
    }
    Ok(())
}

pub(super) async fn check_booking(
    db: &mut PgConnection,
    env: &Envelope,
    trade: &Trade,
) -> Result<()> {
    // Recheck legacy or out-of-order messages under the same locks as new deliveries.
    register(db, env, trade).await?;
    if let Some(original) = trade.supersedes_posting_id {
        let eligible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM finance_trade_replacement link
            JOIN finance_current_rejection($1,$2) r ON (r.version,r.rejection)=(link.original_version,link.rejected_event_id)
            WHERE link.org_id=$1 AND link.original_posting_id=$2 AND link.replacement_posting_id=$3)")
            .bind(env.org_id).bind(original).bind(env.aggregate_id).fetch_one(db).await?;
        if !eligible {
            return Err(Error::invalid("TRADE_ORIGINAL_MISMATCH"));
        }
    }
    Ok(())
}
