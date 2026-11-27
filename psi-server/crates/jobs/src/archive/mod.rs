mod alerts;
pub use alerts::archive_alert_next;

use sqlx::PgPool;

pub async fn archive_next(db: &PgPool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let outgoing = sqlx::query(include_str!("outbox.sql"))
        .execute(&mut *tx)
        .await?;
    let incoming = sqlx::query(include_str!("inbox.sql"))
        .execute(&mut *tx)
        .await?;
    let dead_letters = sqlx::query(include_str!("dead_letter.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(outgoing.rows_affected() + incoming.rows_affected() + dead_letters.rows_affected() > 0)
}
