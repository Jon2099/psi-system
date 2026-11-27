use anyhow::Context;
use chrono::{DateTime, Utc};
use futures_util::TryStreamExt;
use object_store::{ObjectStore, WriteMultipart, path::Path};
use psi_application::trace_export::{ROWS_SQL, Scope, TraceRow, storage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use std::{io::SeekFrom, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter},
};
use uuid::Uuid;

#[derive(FromRow)]
struct Job {
    id: Uuid,
    #[sqlx(flatten)]
    scope: Scope,
}

struct Snapshot {
    file: File,
    at: DateTime<Utc>,
    rows: i64,
    bytes: i64,
    digest: Vec<u8>,
    contact_cases: Vec<Uuid>,
}

const MAX_ATTEMPT: Duration = Duration::from_secs(8 * 60);

pub async fn run_next(
    db: &PgPool,
    store: &dyn ObjectStore,
    clock: &psi_clock::Clock,
) -> sqlx::Result<bool> {
    let lease = Uuid::now_v7();
    let job: Option<Job> = sqlx::query_as(
        "WITH exhausted AS (
            UPDATE trace_export SET status='failed',error_code='EXPORT_RETRIES_EXHAUSTED',
                lease_id=NULL,lease_until=NULL
            WHERE status='running' AND attempts=3 AND lease_until<=clock_timestamp()
         ), candidate AS (
            SELECT org_id,id FROM trace_export WHERE attempts<3
                AND expires_at>clock_timestamp() AND retry_at<=clock_timestamp()
                AND (status='queued' OR (status='running' AND lease_until<=clock_timestamp()))
            ORDER BY retry_at,id LIMIT 1 FOR UPDATE SKIP LOCKED
         )
         UPDATE trace_export e SET status='running',attempts=attempts+1,lease_id=$1,
            lease_until=clock_timestamp()+interval '10 minutes'
         FROM candidate c WHERE (e.org_id,e.id)=(c.org_id,c.id) RETURNING e.*",
    )
    .bind(lease)
    .fetch_optional(db)
    .await?;
    let Some(job) = job else { return Ok(false) };
    let path = storage::key(job.scope.org_id, job.id, lease);
    let outcome = tokio::time::timeout(MAX_ATTEMPT, async {
        let Some(snapshot) = capture(db, &job).await.context("snapshot capture failed")? else {
            return Ok(None);
        };
        anyhow::ensure!(clock.healthy(), "worker clock is untrusted");
        let (snapshot, tag) = upload(store, &path, snapshot)
            .await
            .context("object upload failed")?;
        Ok::<_, anyhow::Error>(Some((snapshot, tag)))
    })
    .await;
    match outcome {
        Ok(Ok(Some((snapshot, tag)))) if clock.healthy() => {
            let published = sqlx::query(
                "UPDATE trace_export SET status='ready',lease_until=NULL,snapshot_at=$4,
                    generated_at=clock_timestamp(),row_count=$5,byte_count=$6,sha256=$7,
                    contact_cases=$8,object_etag=$9
                 WHERE org_id=$1 AND id=$2 AND lease_id=$3 AND status='running'
                    AND lease_until>clock_timestamp() AND expires_at>clock_timestamp()",
            )
            .bind(job.scope.org_id)
            .bind(job.id)
            .bind(lease)
            .bind(snapshot.at)
            .bind(snapshot.rows)
            .bind(snapshot.bytes)
            .bind(snapshot.digest)
            .bind(snapshot.contact_cases)
            .bind(tag)
            .execute(db)
            .await?
            .rows_affected();
            if published == 0 {
                discard(store, &path).await;
            }
        }
        Ok(Ok(None)) => requeue(db, &job, lease, Some("EXPORT_SCOPE_CHANGED")).await?,
        other => {
            let reason = match &other {
                Ok(Err(error)) => error.to_string(),
                Ok(Ok(_)) => "worker clock is untrusted".to_owned(),
                Err(_) => "attempt timed out".to_owned(),
            };
            tracing::warn!(export_id=%job.id, reason, "trace export attempt did not finish");
            discard(store, &path).await;
            requeue(db, &job, lease, None).await?;
        }
    }
    Ok(true)
}

async fn requeue(db: &PgPool, job: &Job, lease: Uuid, permanent: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE trace_export SET
            status=CASE WHEN $4::text IS NOT NULL OR attempts=3 THEN 'failed' ELSE 'queued' END,
            error_code=coalesce($4,CASE WHEN attempts=3 THEN 'EXPORT_RETRIES_EXHAUSTED' END),
            lease_id=NULL,lease_until=NULL,retry_at=clock_timestamp()+attempts*interval '30 seconds'
         WHERE org_id=$1 AND id=$2 AND lease_id=$3 AND status='running'",
    )
    .bind(job.scope.org_id)
    .bind(job.id)
    .bind(lease)
    .bind(permanent)
    .execute(db)
    .await?;
    Ok(())
}

async fn capture(db: &PgPool, job: &Job) -> anyhow::Result<Option<Snapshot>> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let scope = &job.scope;
    let Some(contact_cases) = scope.contact_cases(&mut tx).await? else {
        return Ok(None);
    };
    let Some(lot) = scope.lot(&mut tx).await? else {
        return Ok(None);
    };
    let at: DateTime<Utc> = sqlx::query_scalar("SELECT transaction_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    let mut snapshot = BufWriter::new(File::from_std(tempfile::tempfile()?));
    let mut digest = Sha256::new();
    let mut bytes = 0;
    let manifest = json!({
        "type":"manifest","format_version":1,"org_id":scope.org_id,
        "export_id":job.id,"requested_by":scope.member_id,"snapshot_at":at,
        "warehouse_ids":scope.warehouse_ids,"lot":lot,
    });
    append(&mut snapshot, &mut digest, &mut bytes, &manifest).await?;
    let mut count = 0;
    {
        let mut rows = sqlx::query_as::<_, TraceRow>(ROWS_SQL)
            .bind(scope.org_id)
            .bind(scope.member_id)
            .bind(scope.lot_id)
            .bind(&scope.warehouse_ids)
            .bind(None::<Uuid>)
            .bind(None::<String>)
            .bind(None::<i64>)
            .bind(scope.include_cost)
            .bind(scope.include_contacts)
            .fetch(&mut *tx);
        while let Some(row) = rows.try_next().await? {
            let line = serde_json::to_value(row)?;
            append(&mut snapshot, &mut digest, &mut bytes, &line).await?;
            count += 1;
        }
    }
    tx.commit().await?;
    snapshot.flush().await?;
    let mut file = snapshot.into_inner();
    file.seek(SeekFrom::Start(0)).await?;
    Ok(Some(Snapshot {
        file,
        at,
        rows: count,
        bytes,
        digest: digest.finalize().to_vec(),
        contact_cases,
    }))
}

async fn append(
    file: &mut BufWriter<File>,
    digest: &mut Sha256,
    bytes: &mut i64,
    row: &Value,
) -> anyhow::Result<()> {
    let mut data = serde_json::to_vec(row)?;
    data.push(b'\n');
    file.write_all(&data).await?;
    digest.update(&data);
    *bytes += i64::try_from(data.len())?;
    Ok(())
}

async fn upload(
    store: &dyn ObjectStore,
    path: &Path,
    mut snapshot: Snapshot,
) -> anyhow::Result<(Snapshot, String)> {
    let mut writer = WriteMultipart::new(store.put_multipart(path).await?);
    let result = async {
        let mut bytes = vec![0; 128 * 1024];
        loop {
            let read = snapshot.file.read(&mut bytes).await?;
            if read == 0 {
                return Ok::<(), anyhow::Error>(());
            }
            writer.wait_for_capacity(2).await?;
            writer.write(&bytes[..read]);
        }
    }
    .await;
    if let Err(error) = result {
        let _ = writer.abort().await;
        return Err(error);
    }
    let tag = writer
        .finish()
        .await?
        .e_tag
        .ok_or_else(|| anyhow::anyhow!("trace export storage omitted the object ETag"))?;
    Ok((snapshot, tag))
}

pub async fn cleanup_next(db: &PgPool, store: &dyn ObjectStore) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id,id,lease_id FROM trace_export WHERE status='ready'
            AND object_deleted_at IS NULL AND expires_at<=clock_timestamp() AND retry_at<=clock_timestamp()
         ORDER BY expires_at,id LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, id, lease)) = row else {
        return Ok(false);
    };
    let deleted = discard(store, &storage::key(org, id, lease)).await;
    sqlx::query(
        "UPDATE trace_export SET object_deleted_at=CASE WHEN $3 THEN clock_timestamp() END,
            retry_at=clock_timestamp()+interval '1 minute' WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(id)
    .bind(deleted)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

async fn discard(store: &dyn ObjectStore, path: &Path) -> bool {
    match store.delete(path).await {
        Ok(()) | Err(object_store::Error::NotFound { .. }) => true,
        Err(_) => {
            tracing::warn!("trace export object cleanup will be retried");
            false
        }
    }
}

#[cfg(test)]
mod tests;
