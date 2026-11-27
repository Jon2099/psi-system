use psi_application::{
    command::{Command, Error},
    members::{self, Change, Create},
};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

fn u(i: u128) -> Uuid {
    Uuid::from_u128(i)
}
fn cmd(sub: u128, key: &str) -> Command<'_> {
    Command {
        org: u(1),
        issuer: "https://issuer.test",
        subject: u(sub),
        key,
        request_id: "member-test",
        correlation_id: None,
    }
}
async fn setup(db: &PgPool) {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await
        .unwrap();
    sqlx::raw_sql("INSERT INTO member_role SELECT org_id,id,'enterprise_admin' FROM member;
        INSERT INTO warehouse(org_id,id,code,name,timezone,kind) SELECT id,'00000000-0000-0000-0000-000000000010','B','B','UTC','saleable' FROM organization").execute(db).await.unwrap();
}
fn input(subject: u128, roles: &[&str]) -> Create {
    Create {
        subject: u(subject),
        issuer: "https://issuer.test".into(),
        roles: roles.iter().map(|s| (*s).into()).collect(),
        reason: " 授予首次岗位 ".into(),
    }
}
async fn new_member(db: &PgPool, subject: u128, roles: &[&str]) -> Uuid {
    let result = members::create(
        db,
        cmd(3, &subject.to_string()),
        input(subject, roles),
        || async { Ok(true) },
    )
    .await
    .unwrap();
    serde_json::from_value(result["member_id"].clone()).unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn authority_boundaries_replay_and_audit(db: PgPool) {
    setup(&db).await;
    assert!(matches!(
        members::create(
            &db,
            cmd(9, "ineligible"),
            input(7, &["purchaser"]),
            || async { panic!("directory call before authorization") }
        )
        .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        members::create(
            &db,
            cmd(3, "ineligible"),
            input(7, &["purchaser"]),
            || async { Ok(false) }
        )
        .await,
        Err(Error::Invalid)
    ));
    let target = new_member(&db, 7, &["salesperson", "purchaser"]).await;
    let replay = members::create(
        &db,
        cmd(3, "7"),
        input(7, &["purchaser", "salesperson"]),
        || async { panic!("verified again on replay") },
    )
    .await
    .unwrap();
    assert_eq!(
        replay["roles"],
        serde_json::json!(["purchaser", "salesperson"])
    );
    assert!(matches!(
        members::create(
            &db,
            cmd(3, "7"),
            input(7, &["warehouse_operator"]),
            || async { panic!() }
        )
        .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        members::create(
            &db,
            cmd(3, "duplicate"),
            input(7, &["purchaser"]),
            || async { Ok(true) }
        )
        .await,
        Err(Error::MemberExists)
    ));
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "self"),
            u(2),
            1,
            "测试",
            Change::Roles(vec!["enterprise_admin".into(), "salesperson".into()])
        )
        .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        members::update(&db, cmd(3, "cost"), target, 1, "测试", Change::Cost(true)).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "warehouse"),
            target,
            1,
            "测试",
            Change::Warehouses(vec![u(0x10)])
        )
        .await,
        Err(Error::Denied)
    ));
    let granted = members::update(
        &db,
        cmd(3, "warehouse"),
        target,
        1,
        " 交接 ",
        Change::Warehouses(vec![u(4)]),
    )
    .await
    .unwrap();
    assert_eq!(granted["version"], 2);
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "obsolete"),
            target,
            1,
            "交接",
            Change::Status(false)
        )
        .await,
        Err(Error::MemberVersion(2))
    ));
    let unchanged = members::update(
        &db,
        cmd(3, "same"),
        target,
        2,
        "保留",
        Change::Warehouses(vec![u(4)]),
    )
    .await
    .unwrap();
    assert_eq!(unchanged["version"], 2);
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(2))
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "warehouse"),
            target,
            1,
            "交接",
            Change::Warehouses(vec![u(4)])
        )
        .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "revoke"),
            target,
            2,
            "交接",
            Change::Warehouses(vec![])
        )
        .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        members::update(
            &db,
            cmd(3, "promote"),
            target,
            2,
            "交接",
            Change::Roles(vec!["enterprise_admin".into()])
        )
        .await,
        Err(Error::Denied)
    ));
    let original = members::create(
        &db,
        cmd(3, "7"),
        input(7, &["salesperson", "purchaser"]),
        || async { panic!() },
    )
    .await
    .unwrap();
    assert_eq!(original["version"], 1);
    assert_eq!(original["warehouse_ids"], serde_json::json!([]));
    assert!(
        !original["allowed_actions"]
            .as_array()
            .unwrap()
            .contains(&Value::from("warehouse_grants.replace"))
    );
    let (before, after, reason): (Value, Value, String) = sqlx::query_as(
        "SELECT before_summary,after_summary,reason FROM audit_event WHERE reason='交接'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(before["warehouse_ids"], serde_json::json!([]));
    assert_eq!(after["warehouse_ids"], serde_json::json!([u(4)]));
    assert_eq!(reason, "交接");
}
#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_last_admin_and_bind_race(db: PgPool) {
    setup(&db).await;
    let second = new_member(&db, 7, &["enterprise_admin"]).await;
    let (first, other) = tokio::join!(
        members::update(&db, cmd(3, "off"), u(2), 1, "交接", Change::Status(false)),
        members::update(&db, cmd(7, "off"), second, 1, "交接", Change::Status(false))
    );
    let remaining = match (first, other) {
        (Ok(_), Err(Error::State)) => 7,
        (Err(Error::State), Ok(_)) => 3,
        other => panic!("{other:?}"),
    };
    let (a, b) = tokio::join!(
        members::create(
            &db,
            cmd(remaining, "one"),
            input(9, &["purchaser"]),
            || async { Ok(true) }
        ),
        members::create(
            &db,
            cmd(remaining, "another"),
            input(9, &["purchaser"]),
            || async { Ok(true) }
        )
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(Error::MemberExists)) | (Err(Error::MemberExists), Ok(_))
    ));
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(members::active_admins(&mut conn, u(1)).await.unwrap(), 1);
}
