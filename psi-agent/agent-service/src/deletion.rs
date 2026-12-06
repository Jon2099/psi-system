use crate::{auth::Principal, error::Error};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use sqlx::{Acquire, Either, PgConnection, PgPool, postgres::PgAdvisoryLock};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Marker {
    pub id: Uuid,
    org_id: Uuid,
    issuer: String,
    subject: Uuid,
    client_id: Option<String>,
    resource: String,
    resource_key: String,
    version: Option<i64>,
    deleted_at: DateTime<Utc>,
}

pub async fn append(
    db: &mut PgConnection,
    user: &Principal,
    resource: &str,
    key: &str,
    version: Option<i64>,
) -> Result<Marker, Error> {
    let row = sqlx::query_as("insert into agent_delete_log(id,org_id,issuer,subject,client_id,resource,resource_key,version)
        values($1,$2,$3,$4,$5,$6,$7,$8) returning *")
        .bind(Uuid::now_v7()).bind(user.org).bind(&user.issuer).bind(user.subject)
        .bind((resource=="memory").then_some(&user.client)).bind(resource).bind(key).bind(version)
        .fetch_one(db).await?;
    Ok(row)
}

pub async fn pending(db: &PgPool) -> Result<Vec<Marker>, Error> {
    Ok(sqlx::query_as(
        "select * from agent_delete_log where archived_at is null order by deleted_at,id limit 50",
    )
    .fetch_all(db)
    .await?)
}

pub async fn prior(
    db: &mut PgConnection,
    user: &Principal,
    resource: &str,
    key: &str,
    version: Option<i64>,
) -> Result<Option<Marker>, Error> {
    Ok(sqlx::query_as(
        "select * from agent_delete_log where org_id=$1 and issuer=$2 and subject=$3
        and resource=$4 and resource_key=$5 and version is not distinct from $6
        and (client_id is null or client_id=$7) order by deleted_at desc limit 1",
    )
    .bind(user.org)
    .bind(&user.issuer)
    .bind(user.subject)
    .bind(resource)
    .bind(key)
    .bind(version)
    .bind(&user.client)
    .fetch_optional(db)
    .await?)
}

pub async fn archive(db: &PgPool, archive: &PgPool, marker: &Marker) -> Result<(), Error> {
    let mut tx = archive.begin().await?;
    let last: i64 = sqlx::query_scalar(
        "select last_seq from agent_delete_archive_head where singleton for update",
    )
    .fetch_one(&mut *tx)
    .await?;
    let inserted = sqlx::query("insert into agent_delete_archive(seq,id,org_id,issuer,subject,client_id,resource,resource_key,version,deleted_at)
        values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) on conflict(id) do nothing")
        .bind(last+1).bind(marker.id).bind(marker.org_id).bind(&marker.issuer).bind(marker.subject)
        .bind(&marker.client_id).bind(&marker.resource).bind(&marker.resource_key).bind(marker.version)
        .bind(marker.deleted_at).execute(&mut *tx).await?;
    if inserted.rows_affected() == 1 {
        sqlx::query("update agent_delete_archive_head set last_seq=$1 where singleton")
            .bind(last + 1)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    if let Err(error) = sqlx::query("update agent_delete_log set archived_at=clock_timestamp() where id=$1 and archived_at is null")
        .bind(marker.id).execute(db).await
    {
        tracing::warn!(marker_id=%marker.id, "agent deletion archive committed but acknowledgement must retry");
        return Err(error.into());
    }
    Ok(())
}

pub fn restore_id() -> Result<Option<Uuid>> {
    let Ok(value) = crate::setting("AGENT_RESTORE_ID") else {
        return Ok(None);
    };
    let id: Uuid = value.parse().context("invalid AGENT_RESTORE_ID")?;
    ensure!(!id.is_nil(), "invalid AGENT_RESTORE_ID");
    Ok(Some(id))
}

pub async fn check_startup(db: &PgPool) -> Result<Option<Uuid>> {
    let id = restore_id()?;
    let required = crate::setting("AGENT_DELETE_ARCHIVE_REQUIRED_SEQ")
        .ok()
        .map(|value| value.parse::<i64>())
        .transpose()
        .context("invalid AGENT_DELETE_ARCHIVE_REQUIRED_SEQ")?;
    ensure!(
        id.is_some() == required.is_some(),
        "set AGENT_RESTORE_ID and AGENT_DELETE_ARCHIVE_REQUIRED_SEQ together"
    );
    check_recovery(db, id.zip(required)).await
}

async fn check_recovery(db: &PgPool, expected: Option<(Uuid, i64)>) -> Result<Option<Uuid>> {
    let state: Option<(Uuid, Option<i64>)> =
        sqlx::query_as("select restore_id,last_seq from agent_restore_state where singleton")
            .fetch_optional(db)
            .await?;
    if let Some((id, required)) = expected {
        ensure!(
            required >= 0
                && state.is_some_and(|(restored, last_seq)| {
                    restored == id && last_seq.is_some_and(|seq| seq >= required)
                }),
            "required Agent deletion replay is incomplete"
        );
    }
    ensure!(
        !matches!(state, Some((_, None))),
        "Agent deletion replay is incomplete"
    );
    Ok(state.map(|(id, _)| id))
}

/// Run only against the restored, isolated business database and its independent archive.
pub async fn replay(db: &PgPool, archive: &PgPool, id: Uuid, required: i64) -> Result<i64> {
    ensure!(
        required >= 0 && !id.is_nil(),
        "invalid Agent restore request"
    );
    let lock = PgAdvisoryLock::new("psi-agent:deletion-restore");
    let Either::Left(mut db) = lock.try_acquire(db.acquire().await?).await? else {
        anyhow::bail!("another Agent deletion replay is active");
    };
    let result = replay_locked(&mut db, archive, id, required).await;
    let unlock = db.release_now().await;
    let head = result?;
    unlock?;
    Ok(head)
}

async fn replay_locked(
    db: &mut PgConnection,
    archive: &PgPool,
    id: Uuid,
    required: i64,
) -> Result<i64> {
    sqlx::query(
        "insert into agent_restore_state (restore_id,last_seq) values ($1,null)
         on conflict (singleton) do update set restore_id=excluded.restore_id,last_seq=null",
    )
    .bind(id)
    .execute(&mut *db)
    .await?;

    let mut read = archive.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *read)
        .await?;
    let head: i64 =
        sqlx::query_scalar("select last_seq from agent_delete_archive_head where singleton")
            .fetch_one(&mut *read)
            .await?;
    let (count, latest): (i64, i64) =
        sqlx::query_as("select count(*),coalesce(max(seq),0) from agent_delete_archive")
            .fetch_one(&mut *read)
            .await?;
    anyhow::ensure!(
        count == head && latest == head && head >= required,
        "deletion archive is incomplete"
    );

    invalidate_runs(db, archive).await?;
    let mut cursor = 0;
    while cursor < head {
        let markers: Vec<(i64, sqlx::types::Json<ArchivedMarker>)> = sqlx::query_as(
            "select seq,to_jsonb(a)
            from agent_delete_archive a where seq>$1 and seq<=$2 order by seq limit 250",
        )
        .bind(cursor)
        .bind(head)
        .fetch_all(&mut *read)
        .await?;
        ensure!(!markers.is_empty(), "deletion archive sequence has a gap");
        let mut tx = (&mut *db).begin().await?;
        for (seq, sqlx::types::Json(marker)) in markers {
            anyhow::ensure!(seq == cursor + 1, "deletion archive sequence has a gap");
            if marker.resource == "conversation" {
                sqlx::query("delete from agent_conversation where id=$1 and org_id=$2 and issuer=$3 and subject=$4")
                    .bind(Uuid::parse_str(&marker.resource_key)?).bind(marker.org_id).bind(&marker.issuer)
                    .bind(marker.subject).execute(&mut *tx).await?;
            } else {
                sqlx::query("insert into agent_memory(org_id,issuer,subject,client_id,key,version,value,updated_at)
                    values($1,$2,$3,$4,$5,$6,null,$7) on conflict (org_id,issuer,subject,client_id,key)
                    do update set version=excluded.version,value=null,updated_at=excluded.updated_at
                    where agent_memory.version<=excluded.version")
                    .bind(marker.org_id).bind(&marker.issuer).bind(marker.subject)
                    .bind(marker.client_id.as_deref().ok_or_else(|| anyhow::anyhow!("missing client in deletion archive"))?)
                    .bind(&marker.resource_key).bind(marker.version).bind(marker.deleted_at).execute(&mut *tx).await?;
            }
            sqlx::query("insert into agent_delete_log(id,org_id,issuer,subject,client_id,resource,resource_key,version,deleted_at,archived_at)
                values($1,$2,$3,$4,$5,$6,$7,$8,$9,clock_timestamp()) on conflict(id) do update set archived_at=excluded.archived_at")
                .bind(marker.id).bind(marker.org_id).bind(&marker.issuer).bind(marker.subject).bind(&marker.client_id)
                .bind(&marker.resource).bind(&marker.resource_key).bind(marker.version).bind(marker.deleted_at)
                .execute(&mut *tx).await?;
            cursor = seq;
        }
        tx.commit().await?;
    }
    read.commit().await?;
    sqlx::query("update agent_restore_state set last_seq=$1 where singleton and restore_id=$2")
        .bind(head)
        .bind(id)
        .execute(&mut *db)
        .await?;
    Ok(head)
}

async fn invalidate_runs(db: &mut PgConnection, archive: &PgPool) -> Result<()> {
    let mut cursor = None;
    loop {
        let batch: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "select id,credential_ref from agent_run where status in ('queued','running')
             and ($1::uuid is null or id>$1) order by id limit 250",
        )
        .bind(cursor)
        .fetch_all(&mut *db)
        .await?;
        let Some(&(last, _)) = batch.last() else {
            return Ok(());
        };
        let (runs, credentials): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
        sqlx::query(
            "delete from agent_vault v using unnest($1::uuid[],$2::uuid[]) as old(run_id,credential_ref)
             where v.id=old.credential_ref and v.run_id=old.run_id",
        )
        .bind(&runs)
        .bind(&credentials)
        .execute(archive)
        .await?;
        sqlx::query(
            "update agent_run set deadline=least(deadline,clock_timestamp()),
             lease_until=case when status='running' then least(lease_until,clock_timestamp()) end
             where id=any($1) and status in ('queued','running')",
        )
        .bind(&runs)
        .execute(&mut *db)
        .await?;
        cursor = Some(last);
    }
}

#[derive(serde::Deserialize)]
struct ArchivedMarker {
    id: Uuid,
    org_id: Uuid,
    issuer: String,
    subject: Uuid,
    client_id: Option<String>,
    resource: String,
    resource_key: String,
    version: Option<i64>,
    deleted_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated local PostgreSQL instance with database creation enabled"]
    async fn recovery_requires_a_complete_archive_and_retires_old_credentials(db: PgPool) {
        sqlx::raw_sql(include_str!("../vault/0001_vault.sql"))
            .execute(&db)
            .await
            .unwrap();

        let org = Uuid::new_v4();
        let subject = Uuid::new_v4();
        let deleted = Uuid::new_v4();
        let retained = Uuid::new_v4();
        let run = Uuid::new_v4();
        let credential = Uuid::new_v4();
        sqlx::query("insert into agent_tenant(org_id) values($1)")
            .bind(org)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "insert into agent_conversation(id,issuer,subject,org_id) values
                     ($1,'fixture',$3,$4),($2,'fixture',$3,$4)",
        )
        .bind(deleted)
        .bind(retained)
        .bind(subject)
        .bind(org)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(r#"insert into agent_run(id,conversation_id,message_id,turn_seq,grant_id,credential_ref,
                    request_hash,input,received_at,deadline,timezone,week_start,calendar_revision,status,lease_epoch,lease_until)
                    values($1,$2,$3,1,$4,$5,'test','{"text":"恢复前的运行"}',clock_timestamp(),clock_timestamp()+interval '5 minutes',
                    'Asia/Shanghai',0,1,'running',2,clock_timestamp()+interval '5 minutes')"#)
            .bind(run).bind(retained).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(credential)
            .execute(&db).await.unwrap();
        let old_worker_run: crate::db::Run = sqlx::query_as(
            "select r.*,c.org_id,c.issuer,c.subject from agent_run r
             join agent_conversation c on c.id=r.conversation_id where r.id=$1",
        )
        .bind(run)
        .fetch_one(&db)
        .await
        .unwrap();
        sqlx::query(
            "insert into agent_vault(id,run_id,expires_at,sealed)
                     values($1,$2,clock_timestamp()+interval '5 minutes','test')",
        )
        .bind(credential)
        .bind(run)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "insert into agent_memory(org_id,issuer,subject,client_id,key,version,value) values
                     ($1,'fixture',$2,'psi-web','default_warehouse',1,'\"old\"'),
                     ($1,'fixture',$2,'another-client','default_warehouse',1,'\"independent\"')",
        )
        .bind(org)
        .bind(subject)
        .execute(&db)
        .await
        .unwrap();

        let restore = Uuid::new_v4();
        assert_eq!(check_recovery(&db, None).await.unwrap(), None);
        assert!(check_recovery(&db, Some((restore, 2))).await.is_err());
        sqlx::query("update agent_delete_archive_head set last_seq=2")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("insert into agent_delete_archive(seq,id,org_id,issuer,subject,client_id,resource,resource_key,version,deleted_at)
            values(2,$1,$2,'fixture',$3,'psi-web','memory','default_warehouse',2,clock_timestamp())")
            .bind(Uuid::new_v4()).bind(org).bind(subject).execute(&db).await.unwrap();
        assert!(replay(&db, &db, restore, 2).await.is_err());
        assert!(check_recovery(&db, None).await.is_err());
        assert!(check_recovery(&db, Some((restore, 2))).await.is_err());
        let untouched: (i64, i64) = sqlx::query_as(
            "select (select count(*) from agent_vault),(select count(*) from agent_conversation)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(untouched, (1, 2));

        sqlx::query("insert into agent_delete_archive(seq,id,org_id,issuer,subject,resource,resource_key,deleted_at)
            values(1,$1,$2,'fixture',$3,'conversation',$4,clock_timestamp())")
            .bind(Uuid::new_v4()).bind(org).bind(subject).bind(deleted.to_string())
            .execute(&db).await.unwrap();
        assert!(replay(&db, &db, restore, 3).await.is_err());
        assert_eq!(replay(&db, &db, restore, 2).await.unwrap(), 2);
        assert_eq!(replay(&db, &db, restore, 2).await.unwrap(), 2);
        assert_eq!(
            check_recovery(&db, Some((restore, 2))).await.unwrap(),
            Some(restore)
        );
        assert!(
            check_recovery(&db, Some((Uuid::new_v4(), 2)))
                .await
                .is_err()
        );
        let remaining: (i64, i64, bool, bool) = sqlx::query_as(
            "select (select count(*) from agent_vault),(select count(*) from agent_conversation),
             deadline<=clock_timestamp(),s.epoch=2 and s.lease_until=r.lease_until
             from agent_run r join agent_tenant_slot s on s.run_id=r.id where r.id=$1",
        )
        .bind(run)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(remaining, (0, 1, true, true));
        assert!(matches!(
            crate::db::renew(&db, &old_worker_run).await,
            Err(Error::LostLease)
        ));
        let preferences: Vec<(i64, Option<serde_json::Value>)> =
            sqlx::query_as("select version,value from agent_memory order by client_id")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            preferences,
            vec![(1, Some(serde_json::json!("independent"))), (2, None)]
        );
    }
}
