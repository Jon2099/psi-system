use sqlx::{
    PgConnection,
    migrate::{Migrate, MigrateError, Migration, Migrator},
};
use std::borrow::Cow;

static MIGRATIONS: Migrator = sqlx::migrate!("../../migrations");

fn baseline_with_line_endings(baseline: &Migration, crlf: bool) -> Migration {
    let lf = baseline.sql.replace("\r\n", "\n");
    let sql = if crlf { lf.replace('\n', "\r\n") } else { lf };
    Migration::new(
        baseline.version,
        baseline.description.clone(),
        baseline.migration_type,
        Cow::Owned(sql),
        baseline.no_tx,
    )
}

pub async fn run(db: &mut PgConnection) -> Result<(), MigrateError> {
    db.lock().await?;
    let result = run_locked(db).await;
    let released = db.unlock().await;
    result.and(released)
}

async fn run_locked(db: &mut PgConnection) -> Result<(), MigrateError> {
    db.ensure_migrations_table().await?;
    let applied = db.list_applied_migrations().await?;
    let migrations = MIGRATIONS
        .iter()
        .map(|migration| {
            if migration.version != 1 {
                return migration.clone();
            }
            let crlf = baseline_with_line_endings(migration, true);
            if applied
                .iter()
                .any(|row| row.version == 1 && row.checksum == crlf.checksum)
            {
                // Preserve the checksum recorded by deployments that ran the CRLF checkout.
                crlf
            } else {
                baseline_with_line_endings(migration, false)
            }
        })
        .collect::<Vec<_>>();
    Migrator {
        migrations: Cow::Owned(migrations),
        locking: false,
        ..Migrator::DEFAULT
    }
    .run_direct(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "../../migrations")]
    async fn accepts_crlf_baseline_without_rewriting_the_history(
        mut db: sqlx::pool::PoolConnection<sqlx::Postgres>,
    ) -> anyhow::Result<()> {
        let baseline = MIGRATIONS
            .iter()
            .find(|migration| migration.version == 1)
            .unwrap();
        let crlf = baseline_with_line_endings(baseline, true);
        sqlx::query("UPDATE _sqlx_migrations SET checksum=$1 WHERE version=1")
            .bind(crlf.checksum.as_ref())
            .execute(&mut *db)
            .await?;
        run(&mut db).await?;
        let history = db.list_applied_migrations().await?;
        assert_eq!(history[0].checksum, crlf.checksum);

        sqlx::query("UPDATE _sqlx_migrations SET checksum=$1 WHERE version=1")
            .bind(&[0u8; 48][..])
            .execute(&mut *db)
            .await?;
        assert!(matches!(
            run(&mut db).await,
            Err(MigrateError::VersionMismatch(1))
        ));
        Ok(())
    }
}
