use chrono::NaiveDate;
use psi_application::trace_export::{LOT_SQL, ROWS_SQL};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

async fn balances(db: &PgPool, expiring: bool, cutoff: Option<NaiveDate>) -> Vec<Value> {
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(include_str!("../sql/balances.sql"))
        .bind(Uuid::from_u128(1))
        .bind(Uuid::from_u128(2))
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<String>)
        .bind(cutoff)
        .bind(None::<Uuid>)
        .bind(10_i64)
        .bind(expiring)
        .fetch_all(db)
        .await
        .unwrap();
    rows.into_iter().map(|(_, item)| item).collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn eligibility_uses_warehouse_calendar_and_current_permissions(db: PgPool) {
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../../application/tests/purchase_fixture.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql("UPDATE sku SET tracking_mode='lot',expiry_required=true,min_ship_days=2,warning_days=3;
        INSERT INTO lot(org_id,id,sku_id,internal_no,label_snapshot,first_received_at,produced_on,expires_on,date_source,
            date_rule_version,verified_at,verified_by)
        SELECT s.org_id,'00000000-0000-0000-0000-000000000007',s.id,'A-1','{}',now(),(now() AT TIME ZONE w.timezone)::date-20,
            (now() AT TIME ZONE w.timezone)::date+2,'supplier_label',1,now(),m.id
        FROM sku s JOIN warehouse w USING(org_id) JOIN member m USING(org_id);
        INSERT INTO stock_control(org_id,warehouse_id,sku_id) SELECT s.org_id,w.id,s.id FROM sku s JOIN warehouse w USING(org_id);
        INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand,reserved,value)
        SELECT l.org_id,'00000000-0000-0000-0000-000000000008',w.id,l.sku_id,l.id,'qualified',6,2,1200 FROM lot l JOIN warehouse w USING(org_id)")
        .execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let row = balances(&db, true, None).await.pop().unwrap();
    assert_eq!(row["sku_code"], "A");
    assert_eq!(row["available_qty"], "4.000000");
    assert_eq!(row["remaining_days"], 2);
    assert!(row.get("value_minor").is_none());
    let expiry: NaiveDate = serde_json::from_value(row["expires_on"].clone()).unwrap();
    assert!(balances(&db, true, expiry.pred_opt()).await.is_empty());
    sqlx::raw_sql("UPDATE member SET cost_access=true; UPDATE sku SET min_ship_days=3")
        .execute(&db)
        .await
        .unwrap();
    let row = balances(&db, false, None).await.pop().unwrap();
    assert_eq!(row["available_qty"], "0.000000");
    assert_eq!(row["on_hand"], "6.000000");
    assert_eq!(row["value_minor"], "1200");
    sqlx::raw_sql("UPDATE sku SET min_ship_days=0; UPDATE lot SET recall_status='blocked'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        balances(&db, false, None).await[0]["available_qty"],
        "0.000000"
    );
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await
        .unwrap();
    assert!(balances(&db, false, None).await.is_empty());
}

async fn trace_page(
    db: &PgPool,
    after: Option<(Uuid, &str)>,
    limit: i64,
) -> sqlx::Result<Vec<(Uuid, String, Value)>> {
    let (id, kind) = after.unzip();
    sqlx::query_as(ROWS_SQL)
        .bind(Uuid::from_u128(1))
        .bind(Uuid::from_u128(2))
        .bind(Uuid::from_u128(10))
        .bind(None::<Vec<Uuid>>)
        .bind(id)
        .bind(kind)
        .bind(limit)
        .bind(true)
        .bind(true)
        .fetch_all(db)
        .await
}
#[sqlx::test(migrations = "../../migrations")]
async fn transit_trace_discloses_only_authorized_endpoints_and_paginates_equal_ids(
    db: PgPool,
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::raw_sql(include_str!("../../application/tests/purchase_fixture.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("trace_fixture.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let first = trace_page(&db, None, 1).await?.pop().unwrap();
    let second = trace_page(&db, Some((first.0, &first.1)), 1)
        .await?
        .pop()
        .unwrap();
    assert_eq!(
        (first.0, first.1.as_str()),
        (Uuid::from_u128(11), "balance")
    );
    assert_eq!((second.0, second.1.as_str()), (first.0, "recall"));
    let rows = trace_page(&db, None, 100).await?;
    let transit = &rows
        .iter()
        .find(|(_, kind, _)| kind == "in_transit")
        .unwrap()
        .2;
    assert_eq!(
        transit["source_warehouse_id"],
        Uuid::from_u128(4).to_string()
    );
    assert!(transit.get("destination_warehouse_id").is_none());
    assert_eq!(transit["remaining_qty"], "2.000000");
    assert_eq!(
        rows.iter().filter(|(_, kind, _)| kind == "balance").count(),
        1
    );
    assert!(first.2.get("value_minor").is_none());
    sqlx::query("UPDATE warehouse_grant SET warehouse_id=$1")
        .bind(Uuid::from_u128(7))
        .execute(&db)
        .await?;
    let rows = trace_page(&db, None, 100).await?;
    let transit = &rows
        .iter()
        .find(|(_, kind, _)| kind == "in_transit")
        .unwrap()
        .2;
    assert!(transit.get("source_warehouse_id").is_none());
    assert_eq!(
        transit["destination_warehouse_id"],
        Uuid::from_u128(7).to_string()
    );
    assert!(
        !rows
            .iter()
            .any(|(_, k, _)| k == "balance" || k == "movement")
    );
    let header = |warehouse: u128| {
        sqlx::query_scalar::<_, Value>(LOT_SQL)
            .bind(Uuid::from_u128(1))
            .bind(Uuid::from_u128(2))
            .bind(Uuid::from_u128(10))
            .bind(vec![Uuid::from_u128(warehouse)])
            .bind("lot")
    };
    let a = header(7).fetch_one(&db).await?;
    let b: Value = sqlx::query_scalar(LOT_SQL)
        .bind(Uuid::from_u128(1))
        .bind(Uuid::from_u128(2))
        .bind(Uuid::from_u128(41))
        .bind(vec![Uuid::from_u128(7)])
        .bind("lot")
        .fetch_one(&db)
        .await?;
    assert_eq!(a["supplier_lot_no"], "LOT-42");
    assert_eq!(a["supplier_lot_no"], b["supplier_lot_no"]);
    assert_ne!(a["producer_id"], b["producer_id"]);
    assert_eq!(b["recall_status"], "clear");
    assert!(header(4).fetch_optional(&db).await?.is_none());
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(header(7).fetch_optional(&db).await?.is_none());
    Ok(())
}
