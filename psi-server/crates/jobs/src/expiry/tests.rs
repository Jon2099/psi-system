use super::*;
use psi_application::{
    alert::{self, Action, Change},
    command::{Command, Error},
};
use serde_json::Value;

fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
async fn schedule(db: &PgPool, at: DateTime<Utc>) -> sqlx::Result<()> {
    let lease = Uuid::now_v7();
    sqlx::query("UPDATE job_schedule SET lease_id=$1,lease_until=now()+interval '1 minute' WHERE job_name='expiry_scan'")
        .bind(lease).execute(db).await?;
    assert!(publish(db, u(1), lease, at, None).await?);
    Ok(())
}
async fn handle(
    db: &PgPool,
    id: Uuid,
    action: Action,
    version: i64,
    key: &str,
) -> Result<Value, Error> {
    alert::change(
        db,
        Command {
            org: u(1),
            issuer: "https://issuer.test",
            subject: u(3),
            key,
            request_id: "expiry-test",
            correlation_id: None,
        },
        id,
        action,
        Change {
            expected_version: version,
            resolution: matches!(action, Action::Resolve).then(|| "已清点实物".into()),
        },
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn expiry_dedup_delivery_recurrence_and_local_midnight(db: PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!(
        "../../../application/tests/purchase_fixture.sql"
    ))
    .execute(&db)
    .await?;
    sqlx::raw_sql("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member;
        UPDATE sku SET tracking_mode='lot',expiry_required=true,warning_days=2;
        INSERT INTO warehouse(org_id,id,code,name,timezone,kind) SELECT id,'00000000-0000-0000-0000-000000000009','W2','第二仓','America/Los_Angeles','saleable' FROM organization;
        INSERT INTO stock_control SELECT w.org_id,w.id,s.id FROM warehouse w JOIN sku s USING(org_id);
        INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,label_snapshot,first_received_at,expires_on)
            SELECT org_id,'00000000-0000-0000-0000-000000000007',id,'milk1','lot','{}',now(),'2032-03-05' FROM sku;
        INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand)
            SELECT w.org_id,gen_random_uuid(),w.id,l.sku_id,l.id,q,2 FROM warehouse w CROSS JOIN lot l CROSS JOIN unnest(ARRAY['pending','qualified']) q;
        ").execute(&db).await?;
    let at: DateTime<Utc> = "2032-03-02T16:00:00Z".parse().unwrap();
    for _ in 0..10 {
        schedule(&db, at).await?;
    }
    let (id, day, count, qty): (Uuid, NaiveDate, i32, String) =
        sqlx::query_as("SELECT id,business_date,occurrences,payload->>'on_hand' FROM alert")
            .fetch_one(&db)
            .await?;
    assert_eq!(
        (day.to_string(), count, qty),
        ("2032-03-03".to_string(), 10, "4.000000".into())
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM alert")
            .fetch_one(&db)
            .await?,
        1
    );
    assert!(deliver_next(&db).await?);
    assert!(!deliver_next(&db).await?);
    let ack = handle(&db, id, Action::Ack, 1, "ack").await.unwrap();
    assert_eq!(ack["version"], 2);
    assert_eq!(ack, handle(&db, id, Action::Ack, 1, "ack").await.unwrap());
    assert!(matches!(
        handle(&db, id, Action::Resolve, 1, "stale").await,
        Err(Error::Version)
    ));
    schedule(&db, at).await?;
    assert!(!deliver_next(&db).await?);
    assert_eq!(
        handle(&db, id, Action::Resolve, 2, "resolve")
            .await
            .unwrap()["version"],
        3
    );
    schedule(&db, at).await?;
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM alert")
            .fetch_one(&db)
            .await?,
        "resolved"
    );
    sqlx::query("UPDATE stock_balance SET on_hand=0")
        .execute(&db)
        .await?;
    schedule(&db, at).await?;
    sqlx::query("UPDATE stock_balance SET on_hand=1")
        .execute(&db)
        .await?;
    schedule(&db, at).await?;
    let row: (String, i64, bool) =
        sqlx::query_as("SELECT status,version,resolved_at IS NULL FROM alert")
            .fetch_one(&db)
            .await?;
    assert_eq!(row, ("open".into(), 4, true));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        handle(&db, id, Action::Ack, 1, "ack").await,
        Err(Error::Hidden)
    ));
    schedule(&db, at + chrono::Days::new(1)).await?;
    let totals:(i64,i64)=sqlx::query_as("SELECT count(*),(SELECT count(*) FROM alert_delivery WHERE status='sent' AND attempts=1) FROM alert").fetch_one(&db).await?;
    assert_eq!(totals, (3, 1));
    // A stale process must roll back every alert and notification it calculated.
    assert!(!publish(&db, u(1), Uuid::now_v7(), at + chrono::Days::new(4), None).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM alert")
            .fetch_one(&db)
            .await?,
        3
    );
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn workers_compete_for_each_due_org_and_recover_abandoned_lease(
    db: PgPool,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO organization(id,name) VALUES($1,'测试')")
        .bind(u(1))
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(scan_next(&db, None), scan_next(&db, None));
    assert_ne!(a?, b?);
    sqlx::query("UPDATE job_schedule SET next_run_at=now(),lease_until=now()+interval '1 minute',lease_id=$1 WHERE job_name='expiry_scan'").bind(u(2)).execute(&db).await?;
    assert!(!scan_next(&db, None).await?);
    sqlx::query("UPDATE job_schedule SET lease_until=now()-interval '1 second' WHERE job_name='expiry_scan'").execute(&db).await?;
    assert!(scan_next(&db, None).await?);
    Ok(())
}
