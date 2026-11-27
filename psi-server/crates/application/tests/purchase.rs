use psi_application::purchase::{self, Command, Create, Error};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

fn draft(qty: &str) -> Create {
    serde_json::from_value(
        json!({"partner_id":Uuid::from_u128(5),"business_date":"2026-11-27","due_on":"2026-12-15",
        "lines":[{"warehouse_id":Uuid::from_u128(4),"sku_id":Uuid::from_u128(6),"unit_code":"件",
        "unit_qty":qty,"ordered":qty,"net_price_per_base":"2.345"}]}),
    )
    .unwrap()
}

fn command(key: &str) -> Command<'_> {
    Command {
        org: Uuid::from_u128(1),
        subject: Uuid::from_u128(3),
        issuer: "https://issuer.test",
        key,
        request_id: "purchase-test",
        correlation_id: None,
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_retries_and_revocation(db: PgPool) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (left, right) = tokio::join!(
        purchase::create(&db, command("new"), draft("3")),
        purchase::create(&db, command("new"), draft("3"))
    );
    let result = left.unwrap();
    assert_eq!(right.unwrap(), result);
    let id = serde_json::from_value(result["id"].clone()).unwrap();
    let cents: i64 = sqlx::query_scalar("SELECT net_minor FROM purchase_order_line")
        .fetch_one(&db)
        .await?;
    assert_eq!(cents, 704);
    assert!(matches!(
        purchase::create(&db, command("new"), draft("4")).await,
        Err(Error::Conflict)
    ));
    let mut invalid = draft("1");
    invalid.lines.extend(draft("0.1").lines);
    assert!(matches!(
        purchase::create(&db, command("bad"), invalid).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        purchase::confirm(&db, command("approve"), id, 2).await,
        Err(Error::Version)
    ));
    let confirmed = purchase::confirm(&db, command("approve"), id, 1)
        .await
        .unwrap();
    assert_eq!(
        confirmed,
        purchase::confirm(&db, command("approve"), id, 1)
            .await
            .unwrap()
    );
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        purchase::confirm(&db, command("approve"), id, 1).await,
        Err(Error::Hidden)
    ));
    assert!(matches!(
        purchase::create(&db, command("new"), draft("3")).await,
        Err(Error::Denied)
    ));
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM purchase_order),(SELECT count(*) FROM purchase_order_line),
        (SELECT count(*) FROM command_result),(SELECT count(*) FROM audit_event)",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(counts, (1, 1, 2, 2));
    Ok(())
}
