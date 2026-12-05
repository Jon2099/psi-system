use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use std::path::Path;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};
use uuid::Uuid;

const AUDIT_PARENT: &str = "public.audit_event";
// The CSV column order is part of format version 1.
const AUDIT_COLUMNS: &str = concat!(
    "org_id,id,actor_ref,actor_issuer,actor_subject,action,resource_type,resource_id,",
    "before_summary,after_summary,result,request_id,correlation_id,reason,source_ip,source_device,occurred_at"
);
const ROWS: &str = "rows.csv";
const MANIFEST: &str = "manifest.json";

pub fn month(input: &str) -> Result<NaiveDate> {
    let first = NaiveDate::parse_from_str(&format!("{input}-01"), "%Y-%m-%d")
        .context("expected YYYY-MM")?;
    ensure!(
        first.format("%Y-%m").to_string() == input && (1..=9998).contains(&first.year()),
        "expected YYYY-MM"
    );
    Ok(first)
}

pub async fn prepare(db: &mut PgConnection, first: Option<NaiveDate>) -> Result<Vec<NaiveDate>> {
    let mut months = Vec::new();
    if let Some(first) = first {
        months.push(first);
    } else {
        months = sqlx::query_scalar(
            "SELECT (date_trunc('month',now() AT TIME ZONE 'UTC')+(n * interval '1 month'))::date
            FROM generate_series(0,3) n ORDER BY n",
        )
        .fetch_all(&mut *db)
        .await?;
    }
    for &date in &months {
        sqlx::query("SELECT ensure_psi_partitions($1)")
            .bind(date)
            .execute(&mut *db)
            .await?;
    }
    Ok(months)
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    format_version: u8,
    parent: String,
    month: NaiveDate,
    until: NaiveDate,
    seal_id: Uuid,
    rows: i64,
    first_occurred_at: Option<DateTime<Utc>>,
    last_occurred_at: Option<DateTime<Utc>>,
    file_sha256: String,
}

fn child(date: NaiveDate) -> String {
    format!("audit_event_{}", date.format("%Y_%m"))
}

async fn settings(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::raw_sql(
        "SET LOCAL TIME ZONE 'UTC'; SET LOCAL DateStyle TO 'ISO, YMD';
        SET LOCAL lock_timeout='3s'; SET LOCAL client_encoding TO 'UTF8'; SET LOCAL search_path=pg_catalog,public;",
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn lock_registry(db: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('psi_monthly_partitions',0))")
        .execute(db)
        .await?;
    Ok(())
}

async fn attached(db: &mut PgConnection, table: &str, month: NaiveDate) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM pg_inherits i JOIN pg_class c ON c.oid=i.inhrelid
          WHERE c.oid=to_regclass($1) AND i.inhparent='public.audit_event'::regclass AND NOT i.inhdetachpending
            AND pg_get_expr(c.relpartbound,c.oid)=format('FOR VALUES FROM (%L) TO (%L)',
              $2::date::timestamptz,$3::date::timestamptz))",
    )
    .bind(table)
    .bind(month)
    .bind(month+Months::new(1))
    .fetch_one(db)
    .await
}

async fn seal(db: &mut PgConnection, month: NaiveDate) -> Result<Uuid> {
    let mut tx = db.begin().await?;
    settings(&mut tx).await?;
    lock_registry(&mut tx).await?;
    let closed: bool =
        sqlx::query_scalar("SELECT $1::date<date_trunc('month',now() AT TIME ZONE 'UTC')::date")
            .bind(month)
            .fetch_one(&mut *tx)
            .await?;
    ensure!(closed, "the UTC audit month is still open");
    let table = format!("public.{}", child(month));
    ensure!(
        attached(&mut tx, &table, month).await?,
        "audit partition is not attached"
    );
    let seal: Option<Uuid> = sqlx::query_scalar(
        "SELECT seal_id FROM psi_archive.audit_month WHERE first_day=$1 AND detached_at IS NULL",
    )
    .bind(month)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(seal) = seal {
        tx.commit().await?;
        return Ok(seal);
    }
    // Parent INSERT statements route to this partition and fire its row trigger.
    sqlx::query(&format!(
        "CREATE TRIGGER audit_month_no_new_row BEFORE INSERT ON {table}
        FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change()"
    ))
    .execute(&mut *tx)
    .await?;
    let seal = Uuid::now_v7();
    sqlx::query("INSERT INTO psi_archive.audit_month(first_day,seal_id) VALUES($1,$2)")
        .bind(month)
        .bind(seal)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(seal)
}

type RowStats = (i64, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

async fn stats(db: &mut PgConnection, table: &str) -> sqlx::Result<RowStats> {
    sqlx::query_as(&format!(
        "SELECT count(*),min(occurred_at),max(occurred_at) FROM {table}"
    ))
    .fetch_one(db)
    .await
}

async fn stream(
    db: &mut PgConnection,
    table: &str,
    mut output: Option<&mut File>,
) -> Result<String> {
    let sql = format!(
        "COPY (SELECT {AUDIT_COLUMNS} FROM {table} ORDER BY org_id,occurred_at,id) TO STDOUT WITH (FORMAT csv, HEADER)"
    );
    let mut rows = db.copy_out_raw(&sql).await?;
    let mut hash = Sha256::new();
    while let Some(data) = rows.try_next().await? {
        hash.update(&data);
        if let Some(file) = output.as_mut() {
            file.write_all(&data).await?
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub async fn export(db: &mut PgConnection, month: NaiveDate, bundle: &Path) -> Result<Manifest> {
    ensure!(!bundle.exists(), "archive bundle already exists");
    let root = bundle
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = tempfile::tempdir_in(root)?;
    let mut file = File::create(temp.path().join(ROWS)).await?;
    let seal_id = seal(db, month).await?;
    let mut tx = db.begin().await?;
    settings(&mut tx).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let table = format!("public.{}", child(month));
    let (rows, first_occurred_at, last_occurred_at) = stats(&mut tx, &table).await?;
    let file_sha256 = stream(&mut tx, &table, Some(&mut file)).await?;
    tx.commit().await?;
    file.sync_all().await?;
    let manifest = Manifest {
        format_version: 1,
        parent: AUDIT_PARENT.into(),
        month,
        until: month + Months::new(1),
        seal_id,
        rows,
        first_occurred_at,
        last_occurred_at,
        file_sha256,
    };
    let mut metadata = File::create(temp.path().join(MANIFEST)).await?;
    metadata
        .write_all(&serde_json::to_vec_pretty(&manifest)?)
        .await?;
    metadata.sync_all().await?;
    drop(metadata);
    drop(file);
    #[cfg(unix)]
    std::fs::File::open(temp.path())?.sync_all()?;
    std::fs::rename(temp.path(), bundle)?;
    #[cfg(unix)]
    std::fs::File::open(root)?.sync_all()?;
    Ok(manifest)
}

impl Manifest {
    async fn read(bundle: &Path) -> Result<(Self, File)> {
        let m: Self = serde_json::from_slice(&tokio::fs::read(bundle.join(MANIFEST)).await?)?;
        let next = m.month.checked_add_months(Months::new(1));
        ensure!(
            m.format_version == 1
                && m.parent == AUDIT_PARENT
                && (1..=9998).contains(&m.month.year())
                && m.month.day() == 1
                && next == Some(m.until)
                && m.rows >= 0,
            "invalid audit manifest"
        );
        let mut file = File::open(bundle.join(ROWS)).await?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0_u8; 65536];
        loop {
            let count = file.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
        }
        ensure!(
            format!("{:x}", hash.finalize()) == m.file_sha256,
            "archive file checksum mismatch"
        );
        use tokio::io::AsyncSeekExt;
        file.rewind().await?;
        Ok((m, file))
    }

    async fn verify_db(&self, db: &mut PgConnection, table: &str) -> Result<()> {
        let actual = stats(db, table).await?;
        ensure!(
            actual == (self.rows, self.first_occurred_at, self.last_occurred_at),
            "archive row count or time range differs"
        );
        ensure!(
            stream(db, table, None).await? == self.file_sha256,
            "archive rows differ from database"
        );
        Ok(())
    }
}

pub async fn detach(db: &mut PgConnection, bundle: &Path) -> Result<Manifest> {
    let (m, _file) = Manifest::read(bundle).await?;
    let mut tx = db.begin().await?;
    settings(&mut tx).await?;
    lock_registry(&mut tx).await?;
    let (detached, checksum, recorded): (bool, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT detached_at IS NOT NULL,file_sha256,row_count
        FROM psi_archive.audit_month WHERE first_day=$1 AND seal_id=$2 FOR UPDATE",
    )
    .bind(m.month)
    .bind(m.seal_id)
    .fetch_optional(&mut *tx)
    .await?
    .context("archive does not match the sealed source partition")?;
    let child = child(m.month);
    if detached {
        ensure!(
            checksum.as_deref() == Some(&m.file_sha256) && recorded == Some(m.rows),
            "archive differs from the detached record"
        );
        m.verify_db(&mut tx, &format!("psi_archive.{child}"))
            .await?;
    } else {
        let table = format!("public.{child}");
        ensure!(
            attached(&mut tx, &table, m.month).await?,
            "sealed partition is missing from audit_event"
        );
        m.verify_db(&mut tx, &table).await?;
        sqlx::query(&format!(
            "ALTER TABLE {AUDIT_PARENT} DETACH PARTITION {table}"
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(&format!("ALTER TABLE {table} SET SCHEMA psi_archive"))
            .execute(&mut *tx)
            .await?;
        // DETACH removes the parent row-trigger clone. Keep the archived copy immutable.
        sqlx::query(&format!(
            "CREATE TRIGGER archived_audit_immutable BEFORE UPDATE OR DELETE ON psi_archive.{child}
            FOR EACH ROW EXECUTE FUNCTION psi_reject_history_change()"
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE psi_archive.audit_month SET detached_at=now(),file_sha256=$2,row_count=$3 WHERE first_day=$1")
            .bind(m.month).bind(&m.file_sha256).bind(m.rows).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(m)
}

pub async fn restore(db: &mut PgConnection, bundle: &Path) -> Result<Manifest> {
    let (m, mut file) = Manifest::read(bundle).await?;
    let mut tx = db.begin().await?;
    settings(&mut tx).await?;
    lock_registry(&mut tx).await?;
    let table = format!("psi_archive.audit_restore_{}", m.month.format("%Y_%m"));
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(&table)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        sqlx::query(&format!("CREATE TABLE {table} (LIKE {AUDIT_PARENT} INCLUDING CONSTRAINTS INCLUDING DEFAULTS INCLUDING INDEXES)"))
            .execute(&mut *tx).await?;
        sqlx::query(&format!(
            "ALTER TABLE {table} ADD CHECK (occurred_at>=DATE '{}' AND occurred_at<DATE '{}')",
            m.month, m.until
        ))
        .execute(&mut *tx)
        .await?;
        let mut copy = tx
            .copy_in_raw(&format!(
                "COPY {table} ({AUDIT_COLUMNS}) FROM STDIN WITH (FORMAT csv, HEADER MATCH)"
            ))
            .await?;
        let mut buffer = vec![0_u8; 65536];
        loop {
            let count = file.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            copy.send(&buffer[..count]).await?;
        }
        ensure!(
            copy.finish().await? == m.rows as u64,
            "restore row count mismatch"
        );
        sqlx::query(&format!("CREATE TRIGGER restored_audit_immutable BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON {table}
            FOR EACH STATEMENT EXECUTE FUNCTION psi_reject_history_change()")).execute(&mut *tx).await?;
    }
    m.verify_db(&mut tx, &table).await?;
    tx.commit().await?;
    Ok(m)
}

#[cfg(test)]
mod tests;
