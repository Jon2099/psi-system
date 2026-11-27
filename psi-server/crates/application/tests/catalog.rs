use psi_application::{
    catalog::{self, New},
    command::{Command, Error},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn u(v: u128) -> Uuid {
    Uuid::from_u128(v)
}
fn cmd(key: &str) -> Command<'_> {
    Command {
        org: u(1),
        issuer: "https://issuer.test",
        subject: u(3),
        key,
        request_id: "catalog-test",
        correlation_id: None,
    }
}
fn sku(body: &Value) -> New {
    New::Sku(serde_json::from_value(body.clone()).unwrap())
}
#[sqlx::test(migrations = "../../migrations")]
async fn new_sku_units_policy_and_permissions(db: PgPool) {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(&db)
        .await
        .unwrap();
    let mut body = json!({"code":"NEW","name":"测试商品","specification":"盒","base_unit":"盒","qty_scale":0,
        "units":[{"unit_code":"箱","measure_mode":"fixed","base_per_unit":"6.5"},{"unit_code":"袋","measure_mode":"weighed"}]});
    assert!(matches!(
        catalog::create(&db, cmd("create"), sku(&body)).await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_capability SELECT org_id,id,'catalog.manage' FROM member")
        .execute(&db)
        .await
        .unwrap();
    let created = catalog::create(&db, cmd("create"), sku(&body))
        .await
        .unwrap();
    assert_eq!(
        created,
        catalog::create(&db, cmd("create"), sku(&body))
            .await
            .unwrap()
    );
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    assert_eq!(created["tracking_mode"], "lot");
    assert_eq!(created["expiry_required"], true);
    let units: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT unit_code,base_per_unit::text FROM sku_unit WHERE sku_id=$1 ORDER BY unit_code",
    )
    .bind(id)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(units.len(), 3);
    assert!(units.contains(&("袋".into(), None)));
    body["units"][0]["base_per_unit"] = "1.0000001".into();
    body["code"] = "BAD".into();
    assert!(matches!(
        catalog::create(&db, cmd("bad"), sku(&body)).await,
        Err(Error::Invalid)
    ));
    let tracking = |version, mode: &str| {
        serde_json::from_value(
            json!({"expected_version":version,"tracking_mode":mode,"expiry_required":false}),
        )
        .unwrap()
    };
    let policy = catalog::tracking(&db, cmd("policy"), id, tracking(1, "serial"))
        .await
        .unwrap();
    assert_eq!(policy["rule_version"], 2);
    sqlx::query("INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,label_snapshot,first_received_at) VALUES($1,$2,$3,'000001','serial','{}',now())")
        .bind(u(1)).bind(Uuid::now_v7()).bind(id).execute(&db).await.unwrap();
    assert_eq!(
        catalog::tracking(&db, cmd("policy"), id, tracking(1, "serial"))
            .await
            .unwrap(),
        policy
    );
    assert!(matches!(
        catalog::tracking(&db, cmd("changed"), id, tracking(2, "quantity")).await,
        Err(Error::State)
    ));
    sqlx::query("DELETE FROM member_capability")
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        catalog::tracking(&db, cmd("policy"), id, tracking(1, "serial")).await,
        Err(Error::Denied)
    ));
}
