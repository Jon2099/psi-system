//! Direct integration tests for the synchronous payment simulator.
//!
//! Run against a disposable database:
//! `FINANCE_TEST_DATABASE_URL=... cargo test --test payment_simulator -- --ignored`

use finance_server::migrate;
use payment_simulator::{Command, Error, Kind, submit};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

async fn pool() -> PgPool {
    let database = std::env::var("FINANCE_TEST_DATABASE_URL").expect("FINANCE_TEST_DATABASE_URL");
    let db = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database)
        .await
        .expect("connect test database");
    migrate(&db, true).await.expect("migrate");
    db
}

fn command(org: Uuid, instruction: Uuid, kind: Kind, amount: i64) -> Command {
    Command {
        org_id: org,
        instruction_id: instruction,
        merchant_id: Uuid::new_v4(),
        partner_id: Uuid::new_v4(),
        kind,
        currency: "CNY".into(),
        amount_minor: amount,
        counterparty_ref: "fixture:payment-simulator".into(),
        payee_snapshot: (kind == Kind::Payout).then(|| serde_json::json!({"payee_version": 1})),
        original_payment_id: None,
        refund_reason: (kind == Kind::Refund).then(|| "fixture return".into()),
    }
}

async fn count(db: &PgPool, org: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM simulated_payment WHERE org_id=$1")
        .bind(org)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn simulator_is_idempotent_and_enforces_refund_limits() {
    let db = pool().await;
    let org = Uuid::new_v4();
    let instruction = Uuid::new_v4();
    let payment = command(org, instruction, Kind::Collection, 1000);

    let mut tx = db.begin().await.unwrap();
    let first = submit(&mut tx, &payment).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let replay = submit(&mut tx, &payment).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(first.operation_id, instruction);
    assert_eq!(replay.operation_id, instruction);
    assert!(first.simulated && replay.simulated);
    assert_eq!(count(&db, org).await, 1);

    let changed = Command {
        amount_minor: 999,
        ..payment.clone()
    };
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &changed).await.unwrap_err(),
        Error::IdempotencyConflict
    ));
    tx.rollback().await.unwrap();
    assert_eq!(count(&db, org).await, 1);

    let mut first_refund = command(org, Uuid::new_v4(), Kind::Refund, 800);
    first_refund.original_payment_id = Some(instruction);
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &first_refund).await.unwrap_err(),
        Error::RefundUnavailable
    ));
    tx.rollback().await.unwrap();
    first_refund.merchant_id = payment.merchant_id;
    first_refund.partner_id = payment.partner_id;
    let mut tx = db.begin().await.unwrap();
    submit(&mut tx, &first_refund).await.unwrap();
    tx.commit().await.unwrap();

    let over = Command {
        instruction_id: Uuid::new_v4(),
        ..first_refund
    };
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &over).await.unwrap_err(),
        Error::RefundUnavailable
    ));
    tx.rollback().await.unwrap();
    assert_eq!(count(&db, org).await, 2);
    let refunded: i64 = sqlx::query_scalar(
        "SELECT refund_minor FROM simulated_payment WHERE org_id=$1 AND instruction_id=$2",
    )
    .bind(org)
    .bind(instruction)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(refunded, 800);
}

#[tokio::test]
#[ignore = "needs disposable PostgreSQL via FINANCE_TEST_DATABASE_URL"]
async fn simulator_rejects_invalid_commands_and_modes() {
    let db = pool().await;
    let org = Uuid::new_v4();

    let mut payout = command(org, Uuid::new_v4(), Kind::Payout, 100);
    payout.payee_snapshot = None;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &payout).await.unwrap_err(),
        Error::InvalidCommand
    ));
    tx.rollback().await.unwrap();

    let mut refund = command(org, Uuid::new_v4(), Kind::Refund, 100);
    refund.original_payment_id = None;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &refund).await.unwrap_err(),
        Error::InvalidCommand
    ));
    tx.rollback().await.unwrap();

    let foreign = Command {
        currency: "USD".into(),
        ..command(org, Uuid::new_v4(), Kind::Collection, 100)
    };
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(&mut tx, &foreign).await.unwrap_err(),
        Error::InvalidCommand
    ));
    tx.rollback().await.unwrap();
    assert_eq!(count(&db, org).await, 0);

    sqlx::query("UPDATE finance_installation SET mode='standard'")
        .execute(&db)
        .await
        .unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        submit(
            &mut tx,
            &command(org, Uuid::new_v4(), Kind::Collection, 100)
        )
        .await
        .unwrap_err(),
        Error::Disabled
    ));
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE finance_installation SET mode='simulation'")
        .execute(&db)
        .await
        .unwrap();
}
