use super::*;
use psi_application::{command::Command, purchase, receipt};
use serde_json::json;

fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn cmd(key: &str) -> Command<'_> {
    Command {
        org: u(1),
        issuer: "https://issuer.test",
        subject: u(3),
        key,
        request_id: "projection-test",
        correlation_id: None,
    }
}
async fn receive(db: &PgPool, source: Uuid, day: NaiveDate, key: &str) {
    let receipt = receipt::create(
        db,
        cmd(key),
        serde_json::from_value(json!({"business_date":day,
        "lines":[{"purchase_line_id":source,"warehouse_id":u(4),"sku_id":u(6),"base_qty":"1"}]}))
        .unwrap(),
    )
    .await
    .unwrap();
    receipt::post(
        db,
        cmd(key),
        serde_json::from_value(receipt["id"].clone()).unwrap(),
        1,
    )
    .await
    .unwrap();
}
async fn business_report(
    db: &PgPool,
    key: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> serde_json::Value {
    psi_application::report::create(
        db,
        cmd(key),
        serde_json::from_value(json!({"basis":"business_date","start":start,"end":end,
        "timezone":"Asia/Shanghai","warehouse_ids":[u(4)],"sku_ids":[u(6)]}))
        .unwrap(),
    )
    .await
    .unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn backdated_receipts_rebuild_prior_closings_but_never_clear_a_newer_marker(
    db: PgPool,
) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!(
        "../../../application/tests/purchase_fixture.sql"
    ))
    .execute(&db)
    .await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member")
        .execute(&db)
        .await?;
    let today: NaiveDate = sqlx::query_scalar("SELECT (now() AT TIME ZONE 'Asia/Shanghai')::date")
        .fetch_one(&db)
        .await?;
    let prior = today - chrono::Days::new(3);
    sqlx::query("SELECT ensure_psi_partitions($1)")
        .bind(prior)
        .execute(&db)
        .await?;
    let input=serde_json::from_value(json!({"business_date":prior,"due_on":today,"partner_id":u(5),
        "lines":[{"sku_id":u(6),"warehouse_id":u(4),"unit_qty":"5","unit_code":"件","ordered":"5","net_price_per_base":"1.23"}]})).unwrap();
    let po = purchase::create(&db, cmd("order"), input).await.unwrap();
    purchase::confirm(
        &db,
        cmd("confirm"),
        serde_json::from_value(po["id"].clone()).unwrap(),
        1,
    )
    .await
    .unwrap();
    let source = sqlx::query_scalar("SELECT id FROM purchase_order_line")
        .fetch_one(&db)
        .await?;
    receive(&db, source, prior, "earlier").await;
    receive(&db, source, today, "open-day").await;
    let lease = Uuid::now_v7();
    let org: Uuid = sqlx::query_scalar(include_str!("claim.sql"))
        .bind(lease)
        .fetch_one(&db)
        .await?;
    assert!(!project_next(&db).await?);
    let old = calculate(&db, org).await?;
    receive(&db, source, prior, "late").await;
    assert!(publish(&db, org, lease, old).await?);
    let view: (i64, i64) = sqlx::query_as(
        "SELECT on_hand::bigint,value FROM inventory_daily_balance WHERE business_date=$1",
    )
    .bind(prior)
    .fetch_one(&db)
    .await?;
    assert_eq!(view, (1, 123));
    let marker: i64 = sqlx::query_scalar("SELECT version FROM report_dirty WHERE business_date=$1")
        .bind(prior)
        .fetch_one(&db)
        .await?;
    assert_eq!(marker, 2);
    sqlx::query("UPDATE member SET cost_access=true")
        .execute(&db)
        .await?;
    let report = business_report(&db, "while-dirty", today, today + chrono::Days::new(1)).await;
    let sku = &report["items"][0];
    assert_eq!(sku["opening_value_minor"], "246");
    assert_eq!(sku["closing_value_minor"], "369");
    assert_eq!(report["evidence_count"], 1);
    // A stale reader may finish after another worker acquires the lease.
    let snapshot = calculate(&db, org).await?;
    assert!(!publish(&db, org, lease, snapshot).await?);
    assert!(project_next(&db).await?);
    assert!(!project_next(&db).await?);
    let view:Vec<(NaiveDate,i64,i64,bool)>=sqlx::query_as("SELECT business_date,on_hand::bigint,value,watermark_at IS NULL AND entry_watermark IS NULL
        FROM inventory_daily_balance ORDER BY business_date").fetch_all(&db).await?;
    assert_eq!(
        view,
        [
            (prior, 2, 246, false),
            (today - chrono::Days::new(1), 2, 246, true)
        ]
    );
    let pending: Vec<NaiveDate> = sqlx::query_scalar("SELECT business_date FROM report_dirty")
        .fetch_all(&db)
        .await?;
    assert_eq!(pending, [today]);
    let fresh = business_report(&db, "clean-checkpoint", today, today + chrono::Days::new(1)).await;
    assert_eq!(fresh["items"], report["items"]);
    let times: Vec<DateTime<Utc>> =
        sqlx::query_scalar("SELECT posted_at FROM stock_entry ORDER BY posted_at")
            .fetch_all(&db)
            .await?;
    let exact=psi_application::report::create(&db,cmd("half-open"),serde_json::from_value(json!({
        "basis":"posted_at","start":times[0],"end":times[1],"timezone":"Asia/Shanghai","sku_ids":[u(6)]})).unwrap()).await.unwrap();
    assert_eq!(exact["evidence_count"], 1);
    assert_eq!(exact["items"][0]["opening_value_minor"], "0");
    assert_eq!(exact["items"][0]["closing_value_minor"], "123");
    sqlx::query("UPDATE stock_balance SET on_hand=on_hand+1")
        .execute(&db)
        .await?;
    let incomplete = business_report(&db, "gap", today, today + chrono::Days::new(1)).await;
    assert_eq!(
        incomplete["items"][0]["missing"],
        "INVENTORY_HISTORY_INCOMPLETE"
    );
    assert!(incomplete["items"][0].get("closing_qty").is_none());
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn evidence_is_owned_scoped_masked_and_expires_after_cleanup(db: PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!(
        "../../../application/tests/purchase_fixture.sql"
    ))
    .execute(&db)
    .await?;
    sqlx::query("UPDATE member SET cost_access=true")
        .execute(&db)
        .await?;
    let input = || {
        serde_json::from_value(json!({"start":"2026-10-01T00:00:00Z","end":"2026-10-02T00:00:00Z","timezone":"UTC","sku_ids":[u(6)]})).unwrap()
    };
    let zero = psi_application::report::create(&db, cmd("empty"), input())
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(zero["id"].clone()).unwrap();
    assert_eq!(zero["items"][0]["closing_qty"], "0");
    assert_eq!(zero["evidence_count"], 0);
    sqlx::query("INSERT INTO report_snapshot_row(org_id,snapshot_id,row_no,data,field_tags)
        VALUES($1,$2,1,'{\"delta_qty\":\"1\",\"delta_value_minor\":\"123\",\"private_note\":\"sensitive\"}','{\"delta_value_minor\":\"cost\"}')")
        .bind(u(1)).bind(id).execute(&db).await?;
    let mut conn = db.acquire().await?;
    let visible = psi_application::report::evidence(
        psi_application::report::Kind::Inventory,
        &mut conn,
        u(1),
        u(2),
        id,
        0,
        10,
    )
    .await
    .unwrap();
    assert_eq!(
        visible[0].data,
        json!({"delta_qty":"1","delta_value_minor":"123"})
    );
    sqlx::query("UPDATE member SET cost_access=false")
        .execute(&db)
        .await?;
    let masked = psi_application::report::evidence(
        psi_application::report::Kind::Inventory,
        &mut conn,
        u(1),
        u(2),
        id,
        0,
        10,
    )
    .await
    .unwrap();
    assert_eq!(masked[0].data, json!({"delta_qty":"1"}));
    assert!(matches!(
        psi_application::report::summary(
            psi_application::report::Kind::Inventory,
            &mut conn,
            u(1),
            u(8),
            id
        )
        .await,
        Err(psi_application::command::Error::Hidden)
    ));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        psi_application::report::create(&db, cmd("empty"), input()).await,
        Err(psi_application::command::Error::Hidden)
    ));
    sqlx::query("UPDATE report_snapshot SET snapshot_at=now()-interval '16 minutes',expires_at=now()-interval '1 minute'").execute(&db).await?;
    sqlx::query("UPDATE command_result SET response_body=jsonb_set(response_body,'{expires_at}',to_jsonb(now()-interval '1 minute'))").execute(&db).await?;
    assert!(super::super::expire_report(&db).await?);
    sqlx::query(
        "UPDATE command_result SET created_at=now()-interval '181 days' WHERE resource_id=$1",
    )
    .bind(id)
    .execute(&db)
    .await?;
    assert!(super::super::prune_command_receipts(&db).await?);
    assert!(!super::super::prune_command_receipts(&db).await?);
    let (status, pruned): (i32, bool) = sqlx::query_as(
        "SELECT response_status,receipt_pruned_at IS NOT NULL FROM command_result WHERE resource_id=$1",
    ).bind(id).fetch_one(&db).await?;
    assert_eq!((status, pruned), (410, true));
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM report_snapshot_row)+(SELECT count(*) FROM report_snapshot)",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(left, 0);
    assert!(matches!(
        psi_application::report::summary(
            psi_application::report::Kind::Inventory,
            &mut conn,
            u(1),
            u(2),
            id
        )
        .await,
        Err(psi_application::command::Error::ReportExpired)
    ));
    Ok(())
}
