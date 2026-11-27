use psi_application::{
    command::{Command, Error},
    sales::{self, Create, Release, Reserve},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn cmd(key: &str) -> Command<'_> {
    Command {
        org: u(1),
        subject: u(3),
        issuer: "https://issuer.test",
        key,
        request_id: "sales-test",
        correlation_id: None,
    }
}
async fn setup(db: &PgPool, mode: &str, expiry: bool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'salesperson' FROM member")
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(4))
        .bind(u(6))
        .execute(db)
        .await?;
    sqlx::query("UPDATE partner SET is_customer=true,min_delivery_days=4")
        .execute(db)
        .await?;
    sqlx::query("UPDATE sku SET tracking_mode=$1,expiry_required=$2")
        .bind(mode)
        .bind(expiry)
        .execute(db)
        .await?;
    Ok(())
}
async fn bucket(
    db: &PgPool,
    n: u128,
    label: &str,
    qty: i32,
    expiry: Option<&str>,
    first: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,label_snapshot,first_received_at,produced_on,expires_on,
        date_source,date_rule_version,verified_by,verified_at) SELECT org_id,$1,id,$2,tracking_mode,'{}',$3::text::timestamptz,
        CASE WHEN expiry_required THEN date '2025-01-01' END,$4::text::date,CASE WHEN expiry_required THEN 'supplier_label' END,
        CASE WHEN expiry_required THEN 1 END,CASE WHEN expiry_required THEN $5::uuid END,CASE WHEN expiry_required THEN now() END FROM sku")
        .bind(u(n)).bind(label).bind(first).bind(expiry).bind(u(2)).execute(db).await?;
    sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
        SELECT org_id,$1,$2,id,$3,tracking_mode,'qualified',$4,$4 FROM sku").bind(u(n+100)).bind(u(4)).bind(u(n)).bind(qty).execute(db).await?;
    Ok(())
}
fn draft(qty: &str) -> Create {
    serde_json::from_value(json!({"partner_id":u(5),"business_date":"2026-11-27","due_on":"2090-03-02","lines":[{"warehouse_id":u(4),
        "sku_id":u(6),"unit_code":"件","unit_qty":qty,"ordered":qty,"net_price_per_base":"2.345"}]})).unwrap()
}
async fn confirmed(db: &PgPool, key: &str, qty: &str) -> (Uuid, Uuid) {
    let d = sales::create(db, cmd(key), draft(qty)).await.unwrap();
    assert_eq!(d, sales::create(db, cmd(key), draft(qty)).await.unwrap());
    let id = serde_json::from_value(d["id"].clone()).unwrap();
    let c = sales::confirm(db, cmd(key), id, 1).await.unwrap();
    assert_eq!(c, sales::confirm(db, cmd(key), id, 1).await.unwrap());
    let line = sqlx::query_scalar("SELECT id FROM sales_order_line WHERE order_id=$1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
    (id, line)
}
fn req(line: Uuid, version: i64, qty: &str) -> Reserve {
    Reserve {
        expected_version: version,
        sales_line_id: line,
        quantity: qty.into(),
    }
}
fn release(version: i64, order: i64, qty: &str) -> Release {
    Release {
        expected_version: version,
        expected_order_version: order,
        quantity: qty.into(),
        reason: "客户调整".into(),
    }
}
fn pick(v: &Value, i: usize) -> Uuid {
    serde_json::from_value(v["allocations"][i]["reservation_id"].clone()).unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_orders_cannot_overallocate_and_retries_preserve_history(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    bucket(&db, 10, "quantity", 5, None, "2026-11-01").await?;
    let (a, la) = confirmed(&db, "A", "8").await;
    let (b, lb) = confirmed(&db, "B", "8").await;
    let (x, y) = tokio::join!(
        sales::reserve(&db, cmd("r1"), a, req(la, 2, "4")),
        sales::reserve(&db, cmd("r2"), b, req(lb, 2, "4"))
    );
    let (order, line, key, first) = match (x, y) {
        (Ok(x), Err(Error::Insufficient)) => (a, la, "r1", x),
        (Err(Error::Insufficient), Ok(y)) => (b, lb, "r2", y),
        pair => panic!("unexpected allocation results {pair:?}"),
    };
    assert_eq!(
        first,
        sales::reserve(&db, cmd(key), order, req(line, 2, "4"))
            .await
            .unwrap()
    );
    assert!(matches!(
        sales::reserve(&db, cmd("new"), order, req(line, 2, "4")).await,
        Err(Error::Version)
    ));
    assert!(matches!(
        sales::reserve(&db, cmd("append"), order, req(line, 3, "2")).await,
        Err(Error::Insufficient)
    ));
    let second = sales::reserve(&db, cmd("append"), order, req(line, 3, "1"))
        .await
        .unwrap();
    let rid = pick(&second, 0);
    assert_eq!(rid, pick(&first, 0));
    assert_eq!(second["remaining_to_allocate"], "3.000000");
    let partial = sales::release(&db, cmd("free"), rid, release(2, 4, "2"))
        .await
        .unwrap();
    assert_eq!(partial["remaining"], "3.000000");
    assert_eq!(
        partial,
        sales::release(&db, cmd("free"), rid, release(2, 4, "2"))
            .await
            .unwrap()
    );
    assert!(!sales::expire_next(&db).await?);
    sqlx::query("UPDATE reservation SET state='pending_realloc',expires_at=now() WHERE id=$1")
        .bind(rid)
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(sales::expire_next(&db), sales::expire_next(&db));
    assert_ne!(a?, b?);
    let state:(String,i64,i64,i64,i64)=sqlx::query_as("SELECT r.state,b.reserved::bigint,b.on_hand::bigint,(SELECT count(*) FROM reservation_event),
        (SELECT count(*) FROM stock_entry) FROM reservation r JOIN stock_balance b ON b.id=r.bucket_id").fetch_one(&db).await?;
    assert_eq!(state, ("expired".into(), 0, 5, 4, 0));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        sales::reserve(&db, cmd(key), order, req(line, 2, "4")).await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn split_fefo_keeps_customer_promise_and_checks_current_sku_policy(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "lot", true).await?;
    for (n, label, expiry, arrival) in [
        (10, "below minimum", "2090-03-05", "2026-01-01"),
        (11, "recalled", "2090-03-06", "2026-01-02"),
        (12, "late expiry", "2090-03-20", "2026-01-03"),
        (13, "same date later receipt", "2090-03-07", "2026-01-05"),
        (14, "same date earlier receipt", "2090-03-07", "2026-01-04"),
    ] {
        bucket(&db, n, label, 2, Some(expiry), arrival).await?;
    }
    sqlx::query("UPDATE lot SET recall_status='blocked' WHERE id=$1")
        .bind(u(11))
        .execute(&db)
        .await?;
    let mut invalid = draft("8");
    invalid.lines[0].min_remaining_days = Some(1);
    assert!(matches!(
        sales::create(&db, cmd("bad"), invalid).await,
        Err(Error::Invalid)
    ));
    let (order, line) = confirmed(&db, "SO", "8").await;
    sqlx::query("UPDATE partner SET min_delivery_days=40")
        .execute(&db)
        .await?;
    let r = sales::reserve(&db, cmd("split"), order, req(line, 2, "3"))
        .await
        .unwrap();
    assert_eq!(r["allocations"][0]["lot_id"], json!(u(14)));
    assert_eq!(r["allocations"][1]["lot_id"], json!(u(13)));
    assert_eq!(r["allocations"][0]["quantity"], "2.000000");
    assert_eq!(r["allocations"][1]["quantity"], "1.000000");
    assert_eq!(r["allocations"][0]["expires_at"], "2090-03-09T16:00:00Z");
    sqlx::query("UPDATE sku SET min_ship_days=10")
        .execute(&db)
        .await?;
    assert!(matches!(
        sales::reserve(&db, cmd("extra"), order, req(line, 3, "3")).await,
        Err(Error::Insufficient)
    ));
    let r = sales::reserve(&db, cmd("extra"), order, req(line, 3, "2"))
        .await
        .unwrap();
    assert_eq!(r["allocations"][0]["lot_id"], json!(u(12)));
    let free = sales::release(&db, cmd("release"), pick(&r, 0), release(1, 4, "2"))
        .await
        .unwrap();
    assert_eq!(free["state"], "released");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn serials_are_indivisible_and_fifo_preserves_leading_zeroes(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "serial", false).await?;
    bucket(&db, 22, "0001", 1, None, "2026-02-01").await?;
    bucket(&db, 21, "0002", 1, None, "2026-03-01").await?;
    let (order, line) = confirmed(&db, "serial", "2").await;
    assert!(matches!(
        sales::reserve(&db, cmd("s"), order, req(line, 2, "0.5")).await,
        Err(Error::Invalid)
    ));
    let result = sales::reserve(&db, cmd("s"), order, req(line, 2, "2"))
        .await
        .unwrap();
    assert_eq!(result["allocations"][0]["serial_no"], "0001");
    assert_eq!(result["allocations"][1]["serial_no"], "0002");
    assert_eq!(result["remaining_to_allocate"], "0.000000");
    assert!(matches!(
        sales::reserve(&db, cmd("over"), order, req(line, 3, "1")).await,
        Err(Error::Insufficient)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn recalled_stock_can_be_reallocated_only_to_an_eligible_bucket_in_the_same_warehouse(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "lot", false).await?;
    bucket(&db, 10, "original", 3, None, "2026-01-01").await?;
    bucket(&db, 11, "replacement", 2, None, "2026-04-01").await?;
    let (order, line) = confirmed(&db, "move", "3").await;
    let r = sales::reserve(&db, cmd("first"), order, req(line, 2, "3"))
        .await
        .unwrap();
    let rid = pick(&r, 0);
    sqlx::query("UPDATE lot SET recall_status='blocked' WHERE id=$1")
        .bind(u(10))
        .execute(&db)
        .await?;
    sqlx::query("UPDATE reservation SET state='pending_realloc',version=version+1 WHERE id=$1")
        .bind(rid)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,'W2','第二仓','Asia/Shanghai','saleable')").bind(u(1)).bind(u(20)).execute(&db).await?;
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(20))
        .bind(u(6))
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
        VALUES($1,$2,$3,$4,$5,'lot','qualified',10,10)").bind(u(1)).bind(u(200)).bind(u(20)).bind(u(6)).bind(u(11)).execute(&db).await?;
    let change = |target, qty| sales::Reallocate {
        target_bucket_id: u(target),
        release: release(2, 3, qty),
    };
    assert!(matches!(
        sales::reallocate(&db, cmd("move"), rid, change(200, "3")).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        sales::reallocate(&db, cmd("move"), rid, change(111, "3")).await,
        Err(Error::Insufficient)
    ));
    let counts: Vec<i64> =
        sqlx::query_scalar("SELECT reserved::bigint FROM stock_balance ORDER BY id")
            .fetch_all(&db)
            .await?;
    assert_eq!(counts, [3, 0, 0]);
    let saved = sales::reallocate(&db, cmd("move"), rid, change(111, "2"))
        .await
        .unwrap();
    assert_eq!(
        saved,
        sales::reallocate(&db, cmd("move"), rid, change(111, "2"))
            .await
            .unwrap()
    );
    assert_eq!(saved["state"], "pending_realloc");
    assert_eq!(saved["remaining"], "1.000000");
    assert_eq!(saved["target"]["lot_id"], json!(u(11)));
    assert_eq!(saved["order_version"], 4);
    let counts: Vec<i64> =
        sqlx::query_scalar("SELECT reserved::bigint FROM stock_balance ORDER BY id")
            .fetch_all(&db)
            .await?;
    assert_eq!(counts, [1, 2, 0]);
    let events: Vec<String> = sqlx::query_scalar("SELECT kind FROM reservation_event ORDER BY id")
        .fetch_all(&db)
        .await?;
    assert_eq!(events, ["allocate", "realloc", "release"]);
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_freeze_blocks_allocation_and_preserves_the_retry(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    bucket(&db, 10, "quantity", 5, None, "2026-11-01").await?;
    let (order, line) = confirmed(&db, "order", "4").await;
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,'COUNT','count_adjust','draft',current_date,$3)")
        .bind(u(1)).bind(u(30)).bind(u(2)).execute(&db).await?;
    sqlx::query("INSERT INTO count_scope(org_id,id,count_doc_id,warehouse_id,sku_id,state,created_by,frozen_by,frozen_at)
        VALUES($1,$2,$3,$4,$5,'frozen',$6,$6,now())").bind(u(1)).bind(u(31)).bind(u(30)).bind(u(4)).bind(u(6)).bind(u(2)).execute(&db).await?;
    assert!(matches!(
        sales::reserve(&db, cmd("retry"), order, req(line, 2, "4")).await,
        Err(Error::Frozen)
    ));
    let reserved: i64 = sqlx::query_scalar("SELECT reserved::bigint FROM stock_balance")
        .fetch_one(&db)
        .await?;
    assert_eq!(reserved, 0);
    sqlx::query("UPDATE count_scope SET state='cancelled',released_by=$1,released_at=now(),released_reason='测试解冻'").bind(u(2)).execute(&db).await?;
    let result = sales::reserve(&db, cmd("retry"), order, req(line, 2, "4"))
        .await
        .unwrap();
    assert_eq!(result["allocated"], "4");
    Ok(())
}

#[path = "sales/shipment.rs"]
mod shipment;

#[path = "sales/count.rs"]
mod count;

#[sqlx::test(migrations = "../../migrations")]
async fn contribution_reports_preserve_confirmation_evidence_and_scope(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::report;
    setup(&db, "quantity", false).await?;
    let (order, _) = confirmed(&db, "real-order", "8").await;
    let query = |start: &str, end: &str, basis: &str| {
        serde_json::from_value(json!({
            "order_id":order,"sku_ids":[u(6)],"timezone":"UTC","basis":basis,"start":start,"end":end
        }))
        .unwrap()
    };
    let by_date = || query("2026-11-27", "2026-11-28", "business_date");
    assert!(matches!(
        report::sales(&db, cmd("replay"), by_date()).await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE member SET cost_access=true")
        .execute(&db)
        .await?;
    let normal = report::sales(&db, cmd("replay"), by_date()).await.unwrap();
    assert_eq!(normal["items"][0]["confirmed_amount_minor"], "1876");
    assert_eq!(normal["items"][0]["net_sales_minor"], "0");
    // A historical confirmed order can retain its business date without any trustworthy confirmation timestamp.
    sqlx::query("UPDATE sales_order SET confirmed_at=NULL WHERE id=$1")
        .bind(order)
        .execute(&db)
        .await?;
    let historical = report::sales(
        &db,
        cmd("historical"),
        query("2001-01-01T00:00:00Z", "2001-01-02T00:00:00Z", "posted_at"),
    )
    .await
    .unwrap();
    assert_eq!(historical["items"][0]["order_time_missing"], true);
    assert!(
        historical["items"][0]
            .get("confirmed_amount_minor")
            .is_none()
    );
    assert_eq!(historical["items"][0]["contribution_minor"], "0");
    let daily = report::sales(&db, cmd("known-day"), by_date())
        .await
        .unwrap();
    assert_eq!(daily["items"], normal["items"]);
    let id = serde_json::from_value(normal["id"].clone()).unwrap();
    let mut conn = db.acquire().await?;
    assert!(matches!(
        report::summary(report::Kind::Inventory, &mut conn, u(1), u(2), id).await,
        Err(Error::Hidden)
    ));
    sqlx::query("UPDATE member SET cost_access=false")
        .execute(&db)
        .await?;
    assert!(matches!(
        report::sales(&db, cmd("replay"), by_date()).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        report::evidence(report::Kind::Sales, &mut conn, u(1), u(2), id, 0, 10).await,
        Err(Error::Denied)
    ));
    Ok(())
}
