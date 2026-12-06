use crate::{
    auth::digest,
    configuration::{Feed, Topic},
};
use anyhow::{Result, ensure};
use futures_util::{StreamExt, pin_mut};
use serde::Deserialize;
use sqlx::PgPool;
use std::collections::BTreeMap;
use uuid::Uuid;

const DEFAULT_ACTIVE: i32 = 8;
const DEFAULT_MODEL_TOKENS: i64 = 1_048_576;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Quotas {
    schema_version: u8,
    revision: i64,
    overrides: BTreeMap<String, i32>,
    #[serde(default)]
    subject_model_daily_tokens: BTreeMap<String, i64>,
}

impl Quotas {
    async fn apply(self, db: &PgPool) -> Result<()> {
        ensure!(
            self.schema_version == 1 && self.revision > 0,
            "invalid quota revision"
        );
        let mut rows = BTreeMap::new();
        for (id, limit) in self.overrides {
            let org = Uuid::parse_str(&id)?;
            ensure!(
                !org.is_nil() && limit >= DEFAULT_ACTIVE && rows.insert(org, limit).is_none(),
                "invalid quota entry"
            );
        }
        let mut model_limits = BTreeMap::new();
        for (id, limit) in self.subject_model_daily_tokens {
            let org = Uuid::parse_str(&id)?;
            ensure!(
                !org.is_nil()
                    && (1..=i64::from(i32::MAX)).contains(&limit)
                    && model_limits.insert(org, limit).is_none(),
                "invalid daily model quota"
            );
        }
        // Preserve the digest for existing publications that only set concurrency.
        let canonical = digest(if model_limits.is_empty() {
            serde_json::to_vec(&rows)?
        } else {
            serde_json::to_vec(&(&rows, &model_limits))?
        });
        let mut tx = db.begin().await?;
        let (current, previous): (i64, Vec<u8>) = sqlx::query_as(
            "select revision,digest from agent_quota_revision
            where singleton for update",
        )
        .fetch_one(&mut *tx)
        .await?;
        if self.revision < current {
            return Ok(());
        }
        if self.revision == current {
            ensure!(
                canonical == previous,
                "quota revision has different content"
            );
            return Ok(());
        }
        let present: Vec<Uuid> = sqlx::query_scalar(
            "select org_id from agent_tenant where active_limit<>$1 or subject_model_daily_tokens<>$2",
        )
        .bind(DEFAULT_ACTIVE)
        .bind(DEFAULT_MODEL_TOKENS)
        .fetch_all(&mut *tx)
        .await?;
        let tenants = rows
            .keys()
            .chain(model_limits.keys())
            .copied()
            .chain(present)
            .collect::<std::collections::BTreeSet<_>>();
        for id in tenants {
            sqlx::query(
                "insert into agent_tenant(org_id,active_limit,subject_model_daily_tokens)
                values($1,$2,$3)
                on conflict(org_id) do update set active_limit=excluded.active_limit,
                    subject_model_daily_tokens=excluded.subject_model_daily_tokens
                where (agent_tenant.active_limit,agent_tenant.subject_model_daily_tokens)
                    is distinct from (excluded.active_limit,excluded.subject_model_daily_tokens)",
            )
            .bind(id)
            .bind(rows.get(&id).copied().unwrap_or(DEFAULT_ACTIVE))
            .bind(
                model_limits
                    .get(&id)
                    .copied()
                    .unwrap_or(DEFAULT_MODEL_TOKENS),
            )
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("update agent_quota_revision set revision=$1,digest=$2 where singleton")
            .bind(self.revision)
            .bind(canonical)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(revision = self.revision, "agent tenant quotas applied");
        Ok(())
    }
}

pub async fn watch(feed: &Feed, db: &PgPool) {
    let updates = feed.updates(Topic::Quotas);
    pin_mut!(updates);
    while let Some(update) = updates.next().await {
        let applied = async {
            let raw = update?;
            let value: Quotas =
                toml::from_str(&raw).map_err(|_| anyhow::anyhow!("invalid quota TOML"))?;
            value.apply(db).await
        }
        .await;
        if let Err(error) = applied {
            tracing::warn!(kind=%error,"agent quotas unavailable, preserving committed revision");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::{self, Run},
        error::Error,
    };
    use std::time::Duration;
    use tokio::task::JoinSet;

    async fn seed(pool: &PgPool, org: Uuid, count: usize) {
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(pool)
            .await
            .unwrap();
        for _ in 0..count {
            let conversation = Uuid::new_v4();
            sqlx::query("insert into agent_conversation(id,issuer,subject,org_id) values($1,'fixture',$2,$3)")
                .bind(conversation).bind(Uuid::new_v4()).bind(org).execute(pool).await.unwrap();
            sqlx::query("insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
                request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,status)
                values($1,$2,$3,1,$4,$5,'test','{\"text\":\"上周库存\"}',clock_timestamp(),
                clock_timestamp()+interval '60 seconds','Asia/Shanghai',0,1,'queued')")
                .bind(Uuid::new_v4()).bind(conversation).bind(Uuid::new_v4())
                .bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(pool).await.unwrap();
        }
    }

    async fn take_ready(pool: &PgPool) -> Vec<Run> {
        let mut replicas = JoinSet::new();
        for _ in 0..4 {
            let pool = pool.clone();
            replicas.spawn(async move {
                let mut claimed = Vec::new();
                let mut misses = 0;
                while misses < 4 {
                    match db::claim(&pool).await.unwrap() {
                        Some((run, _)) => {
                            claimed.push(run);
                            misses = 0;
                        }
                        None => {
                            misses += 1;
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                    }
                }
                claimed
            });
        }
        let mut claimed = Vec::new();
        while let Some(replica) = replicas.join_next().await {
            claimed.extend(replica.unwrap());
        }
        claimed
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn quota_publication_rejects_invalid_or_conflicting_snapshots(pool: PgPool) {
        let first = Uuid::from_u128(0xa);
        let second = Uuid::from_u128(0xb);
        let publish = |raw: String| {
            let pool = pool.clone();
            async move { toml::from_str::<Quotas>(&raw)?.apply(&pool).await }
        };
        let snapshot = |revision, entries: String| {
            format!("schema_version=1\nrevision={revision}\n[overrides]\n{entries}")
        };
        let read = || async {
            sqlx::query_as::<_, (i64, i32, i32)>(
                "select revision,
                 coalesce((select active_limit from agent_tenant where org_id=$1), 8),
                 coalesce((select active_limit from agent_tenant where org_id=$2), 8)
                 from agent_quota_revision where singleton",
            )
            .bind(first)
            .bind(second)
            .fetch_one(&pool)
            .await
            .unwrap()
        };

        let initial = snapshot(10, format!("{first}=16\n{second}=12"));
        let (left, right) = tokio::join!(publish(initial.clone()), publish(initial));
        left.unwrap();
        right.unwrap();
        assert_eq!(read().await, (10, 16, 12));

        publish(snapshot(9, String::new())).await.unwrap();
        assert_eq!(read().await, (10, 16, 12));
        let invalid = [
            snapshot(10, format!("{first}=24")),
            snapshot(11, format!("{first}=24\n{second}=7")),
            snapshot(11, format!("{first}=24\ninvalid=16")),
            snapshot(11, format!("{first}=24\n{first}=16")),
            snapshot(11, format!("{first}=24\n{}=16", first.simple())),
            snapshot(11, format!("{first}=24\n{second}=16.5")),
            "schema_version=1\nrevision=11\n".to_owned(),
        ];
        for raw in invalid {
            assert!(publish(raw).await.is_err());
            assert_eq!(read().await, (10, 16, 12));
        }

        publish(snapshot(12, format!("{first}=16"))).await.unwrap();
        assert_eq!(read().await, (12, 16, 8));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn quota_publication_and_first_claim_follow_the_tenant_lock(pool: PgPool) {
        let first = Uuid::from_u128(0xa);
        let second = Uuid::from_u128(0xb);
        seed(&pool, first, 2).await;
        seed(&pool, second, 0).await;
        let publish = |revision, overrides| {
            let pool = pool.clone();
            tokio::spawn(async move {
                Quotas {
                    schema_version: 1,
                    revision,
                    overrides,
                    subject_model_daily_tokens: BTreeMap::new(),
                }
                .apply(&pool)
                .await
            })
        };
        let committed = || async {
            sqlx::query_as::<_, (i64, i32, i32)>(
                "select revision,a.active_limit,b.active_limit from agent_quota_revision
                 join agent_tenant a on a.org_id=$1 join agent_tenant b on b.org_id=$2 where singleton",
            )
            .bind(first)
            .bind(second)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let wait_for_block = |blocker| {
            let pool = &pool;
            async move {
                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        let blocked: Option<i32> = sqlx::query_scalar(
                            "select pid from pg_stat_activity where datname=current_database()
                             and $1=any(pg_blocking_pids(pid)) limit 1",
                        )
                        .bind(blocker)
                        .fetch_optional(pool)
                        .await
                        .unwrap();
                        if let Some(pid) = blocked {
                            return pid;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("quota and claim operations should be waiting on the fixture lock")
            }
        };

        let mut holder = pool.begin().await.unwrap();
        let (holder_pid, first_run): (i32, Uuid) = sqlx::query_as(
            "select pg_backend_pid(),id from agent_run order by received_at,id limit 1 for update",
        )
        .fetch_one(&mut *holder)
        .await
        .unwrap();
        let claim_pool = pool.clone();
        let claiming =
            tokio::spawn(async move { db::claim(&claim_pool).await.unwrap().unwrap().0 });
        wait_for_block(holder_pid).await;
        let expansion = publish(
            1,
            BTreeMap::from([(first.to_string(), 16), (second.to_string(), 12)]),
        );
        tokio::time::timeout(Duration::from_secs(2), expansion)
            .await
            .expect("a locked run must not hold up quota publication")
            .unwrap()
            .unwrap();
        holder.commit().await.unwrap();
        let claimed = claiming.await.unwrap();
        assert_eq!(claimed.id, first_run);
        db::finish(&pool, &claimed, "completed", None, None, &[])
            .await
            .unwrap();

        let mut holder = pool.begin().await.unwrap();
        let holder_pid: i32 = sqlx::query_scalar(
            "select pg_backend_pid() from agent_tenant where org_id=$1 for no key update",
        )
        .bind(second)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
        let withdrawal = publish(2, BTreeMap::new());
        let publisher_pid = wait_for_block(holder_pid).await;
        assert!(db::claim(&pool).await.unwrap().is_none());
        let interrupted: bool = sqlx::query_scalar("select pg_cancel_backend($1)")
            .bind(publisher_pid)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(interrupted);
        assert!(withdrawal.await.unwrap().is_err());
        assert_eq!(committed().await, (1, 16, 12));

        let withdrawal = publish(2, BTreeMap::new());
        wait_for_block(holder_pid).await;
        assert!(db::claim(&pool).await.unwrap().is_none());
        holder.commit().await.unwrap();
        withdrawal.await.unwrap().unwrap();
        assert_eq!(committed().await, (2, 8, 8));
        let (next, _) = db::claim(&pool).await.unwrap().unwrap();
        assert_eq!(next.org_id, first);
        assert_ne!(next.id, first_run);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn shared_quota_downgrade_and_takeover(pool: PgPool) {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        seed(&pool, first, 20).await;
        seed(&pool, second, 12).await;

        let claimed = take_ready(&pool).await;
        let mut first_runs: Vec<_> = claimed
            .iter()
            .filter(|run| run.org_id == first)
            .cloned()
            .collect();
        assert_eq!(first_runs.len(), 8);
        assert_eq!(claimed.iter().filter(|run| run.org_id == second).count(), 8);

        Quotas {
            schema_version: 1,
            revision: 1,
            overrides: BTreeMap::from([(first.to_string(), 16)]),
            subject_model_daily_tokens: BTreeMap::new(),
        }
        .apply(&pool)
        .await
        .unwrap();
        let extra = take_ready(&pool).await;
        assert_eq!(extra.len(), 8);
        assert!(extra.iter().all(|run| run.org_id == first));
        first_runs.extend(extra);
        let slots: Vec<Uuid> = sqlx::query_scalar(
            "select run_id from agent_tenant_slot where org_id=$1 order by slot_no",
        )
        .bind(first)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(slots.len(), 16);
        first_runs.sort_by_key(|run| slots.iter().position(|id| *id == run.id).unwrap());

        Quotas {
            schema_version: 1,
            revision: 2,
            overrides: BTreeMap::new(),
            subject_model_daily_tokens: BTreeMap::new(),
        }
        .apply(&pool)
        .await
        .unwrap();
        assert!(
            Quotas {
                schema_version: 1,
                revision: 3,
                overrides: BTreeMap::from([(first.to_string(), 16), (second.to_string(), 7)]),
                subject_model_daily_tokens: BTreeMap::new(),
            }
            .apply(&pool)
            .await
            .is_err()
        );
        for run in &first_runs[..8] {
            db::finish(&pool, run, "completed", None, None, &[])
                .await
                .unwrap();
        }
        let remaining: Vec<i32> = sqlx::query_scalar(
            "select slot_no from agent_tenant_slot where org_id=$1 order by slot_no",
        )
        .bind(first)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, (9..=16).collect::<Vec<_>>());
        assert!(take_ready(&pool).await.is_empty());
        db::finish(&pool, &first_runs[8], "completed", None, None, &[])
            .await
            .unwrap();
        let mut next = take_ready(&pool).await;
        assert_eq!(next.len(), 1);
        let old = next.pop().unwrap();
        assert_eq!(old.org_id, first);

        let mut cancelled = pool.begin().await.unwrap();
        assert_eq!(
            db::cancel(&mut cancelled, old.id).await.unwrap(),
            "cancelled"
        );
        let inside: i64 =
            sqlx::query_scalar("select count(*) from agent_tenant_slot where run_id=$1")
                .bind(old.id)
                .fetch_one(&mut *cancelled)
                .await
                .unwrap();
        assert_eq!(inside, 0);
        cancelled.rollback().await.unwrap();
        let before: (i32, i64) =
            sqlx::query_as("select slot_no,epoch from agent_tenant_slot where run_id=$1")
                .bind(old.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(before, (1, old.lease_epoch));

        sqlx::query(
            "update agent_run set lease_until=clock_timestamp()-interval '1 second' where id=$1",
        )
        .bind(old.id)
        .execute(&pool)
        .await
        .unwrap();
        let (taken, _) = db::claim(&pool).await.unwrap().unwrap();
        assert_eq!((taken.id, taken.lease_epoch), (old.id, old.lease_epoch + 1));
        assert!(matches!(
            db::renew(&pool, &old).await,
            Err(Error::LostLease)
        ));
        assert!(matches!(
            db::finish(&pool, &old, "completed", None, None, &[]).await,
            Err(Error::LostLease)
        ));
        db::renew(&pool, &taken).await.unwrap();
        let successor: (i32, i64, bool) = sqlx::query_as(
            "select s.slot_no,s.epoch,s.lease_until=r.lease_until from agent_tenant_slot s
             join agent_run r on r.id=s.run_id where s.run_id=$1",
        )
        .bind(taken.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(successor, (before.0, taken.lease_epoch, true));
        db::finish(&pool, &taken, "completed", None, None, &[])
            .await
            .unwrap();
        let delivery: i64 = sqlx::query_scalar(
            "select count(*) from agent_event where run_id=$1 and kind='answer_ready'",
        )
        .bind(old.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(delivery, 1);
        let leftover: i64 =
            sqlx::query_scalar("select count(*) from agent_tenant_slot where run_id=$1")
                .bind(taken.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(leftover, 0);
    }
}
