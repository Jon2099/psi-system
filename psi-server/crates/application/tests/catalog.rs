use psi_application::{
    catalog::{self, Edit, Entity, New, Revision, SkuEdit, UnitChange, Warehouse},
    command::{Command, Error},
    purchase,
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

fn revision(version: i64) -> Revision {
    Revision {
        expected_version: version,
        reason: "修订档案".into(),
    }
}

fn sku_edit(name: &str, base: &str) -> Edit {
    Edit::Sku(SkuEdit {
        code: "A".into(),
        name: name.into(),
        specification: "新规格".into(),
        base_unit: base.into(),
        qty_scale: 0,
        inspection_required: false,
        min_receipt_days: 0,
        min_ship_days: 0,
        warning_days: 0,
        storage_requirements: Some("干燥处".into()),
    })
}

fn purchase_input() -> purchase::Create {
    serde_json::from_value(json!({"partner_id":u(5),"business_date":"2026-12-05","due_on":"2026-12-08",
        "lines":[{"warehouse_id":u(4),"sku_id":u(6),"unit_code":"件","unit_qty":"2","ordered":"2","net_price_per_base":"9"}]})).unwrap()
}

async fn fixtures(db: &PgPool) {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await
        .unwrap();
}

async fn allow_catalog(db: &PgPool) {
    sqlx::query("INSERT INTO member_capability SELECT org_id,id,'catalog.manage' FROM member")
        .execute(db)
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn maintenance_keeps_order_snapshots_and_rejects_stale_or_unauthorized_writes(db: PgPool) {
    fixtures(&db).await;
    let doc = purchase::create(&db, cmd("original-order"), purchase_input())
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(doc["id"].clone()).unwrap();
    purchase::confirm(&db, cmd("confirm-original"), id, 1)
        .await
        .unwrap();
    assert!(matches!(
        catalog::edit(
            &db,
            cmd("edit"),
            u(6),
            revision(1),
            sku_edit("新名称", "件")
        )
        .await,
        Err(Error::Denied)
    ));
    allow_catalog(&db).await;
    let initial = catalog::edit(
        &db,
        cmd("edit"),
        u(6),
        revision(1),
        sku_edit("新名称", "件"),
    )
    .await
    .unwrap();
    assert_eq!(initial["catalog_version"], 2);
    assert_eq!(
        catalog::edit(
            &db,
            cmd("edit"),
            u(6),
            revision(1),
            sku_edit("新名称", "件")
        )
        .await
        .unwrap(),
        initial
    );
    assert!(matches!(
        catalog::edit(
            &db,
            cmd("edit"),
            u(6),
            revision(1),
            sku_edit("换内容", "件")
        )
        .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        catalog::edit(
            &db,
            cmd("stale"),
            u(6),
            revision(1),
            sku_edit("旧页编辑", "件")
        )
        .await,
        Err(Error::Version)
    ));
    assert!(matches!(
        catalog::edit(
            &db,
            cmd("units-locked"),
            u(6),
            revision(2),
            sku_edit("新名称", "盒")
        )
        .await,
        Err(Error::CatalogStructureLocked)
    ));
    let partner = |name| {
        Edit::Partner(
            serde_json::from_value(json!({"code":"SUP","name":name,"is_supplier":true,
        "min_delivery_days":2,"contact_ref":"QA 联系编号"}))
            .unwrap(),
        )
    };
    catalog::edit(
        &db,
        cmd("edit-partner"),
        u(5),
        revision(1),
        partner("更新后供应商"),
    )
    .await
    .unwrap();
    let snapshots: (String,String) = sqlx::query_as("SELECT o.partner_name,l.sku_description
        FROM purchase_order o JOIN purchase_order_line l ON (l.org_id,l.order_id)=(o.org_id,o.id) WHERE o.id=$1")
        .bind(id).fetch_one(&db).await.unwrap();
    assert_eq!(snapshots, ("测试供应商".into(), "商品 测试规格".into()));
    assert!(matches!(
        catalog::set_enabled(
            &db,
            cmd("warehouse-open-order"),
            u(4),
            Entity::Warehouse,
            revision(1),
            false
        )
        .await,
        Err(Error::WarehouseInUse)
    ));
    catalog::set_enabled(
        &db,
        cmd("disable-sku"),
        u(6),
        Entity::Sku,
        revision(2),
        false,
    )
    .await
    .unwrap();
    assert!(matches!(
        purchase::create(&db, cmd("blocked-sku"), purchase_input()).await,
        Err(Error::Invalid)
    ));
    catalog::set_enabled(&db, cmd("enable-sku"), u(6), Entity::Sku, revision(3), true)
        .await
        .unwrap();
    catalog::set_enabled(
        &db,
        cmd("disable-partner"),
        u(5),
        Entity::Partner,
        revision(2),
        false,
    )
    .await
    .unwrap();
    assert!(matches!(
        purchase::create(&db, cmd("blocked-partner"), purchase_input()).await,
        Err(Error::Invalid)
    ));
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE action='sku.edit' AND resource_id=$1",
    )
    .bind(u(6))
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(events, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn maintains_unused_units_and_manual_warehouses(db: PgPool) {
    fixtures(&db).await;
    allow_catalog(&db).await;
    let unit = |factor: &str| UnitChange::Set {
        unit_code: "箱".into(),
        measure_mode: "fixed".into(),
        base_per_unit: Some(factor.into()),
    };
    catalog::unit(&db, cmd("pack-create"), u(6), revision(1), unit("12"))
        .await
        .unwrap();
    catalog::unit(&db, cmd("pack-edit"), u(6), revision(2), unit("24"))
        .await
        .unwrap();
    let factor: String = sqlx::query_scalar(
        "SELECT base_per_unit::text FROM sku_unit WHERE org_id=$1 AND sku_id=$2 AND unit_code='箱'",
    )
    .bind(u(1))
    .bind(u(6))
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(factor, "24.000000");
    catalog::unit(
        &db,
        cmd("pack-remove"),
        u(6),
        revision(3),
        UnitChange::Remove {
            unit_code: "箱".into(),
        },
    )
    .await
    .unwrap();
    catalog::edit(
        &db,
        cmd("base-change"),
        u(6),
        revision(4),
        sku_edit("新商品", "盒"),
    )
    .await
    .unwrap();
    let new_base: String =
        sqlx::query_scalar("SELECT unit_code FROM sku_unit WHERE org_id=$1 AND sku_id=$2")
            .bind(u(1))
            .bind(u(6))
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(new_base, "盒");
    let warehouse = |name: &str, zone: &str, kind: &str| Warehouse {
        code: "NEW-WH".into(),
        name: name.into(),
        timezone: zone.into(),
        kind: kind.into(),
    };
    assert!(matches!(
        catalog::create(
            &db,
            cmd("bad-zone"),
            New::Warehouse(warehouse("库", "Invalid/Zone", "saleable"))
        )
        .await,
        Err(Error::WarehouseTimezoneInvalid)
    ));
    let created = catalog::create(
        &db,
        cmd("new-warehouse"),
        New::Warehouse(warehouse("新仓", "Asia/Shanghai", "saleable")),
    )
    .await
    .unwrap();
    let id: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let updated = catalog::edit(
        &db,
        cmd("edit-warehouse"),
        id,
        revision(1),
        Edit::Warehouse(warehouse("新隔离仓", "Asia/Tokyo", "quarantine")),
    )
    .await
    .unwrap();
    assert_eq!(updated["catalog_version"], 2);
    catalog::set_enabled(
        &db,
        cmd("disable-warehouse"),
        id,
        Entity::Warehouse,
        revision(2),
        false,
    )
    .await
    .unwrap();
    catalog::set_enabled(
        &db,
        cmd("enable-warehouse"),
        id,
        Entity::Warehouse,
        revision(3),
        true,
    )
    .await
    .unwrap();
    let grants: i64 =
        sqlx::query_scalar("SELECT count(*) FROM warehouse_grant WHERE warehouse_id=$1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(grants, 0);
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind,system_managed) VALUES($1,$2,'SYS','系统','Asia/Shanghai','transit',true)")
        .bind(u(1)).bind(u(99)).execute(&db).await.unwrap();
    assert!(matches!(
        catalog::set_enabled(
            &db,
            cmd("protected"),
            u(99),
            Entity::Warehouse,
            revision(1),
            false
        )
        .await,
        Err(Error::Hidden)
    ));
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
