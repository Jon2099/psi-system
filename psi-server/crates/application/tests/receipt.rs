use psi_application::{
    command::{Command, Error},
    purchase, receipt,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn command(key: &str) -> Command<'_> {
    Command {
        org: Uuid::from_u128(1),
        issuer: "https://issuer.test",
        subject: Uuid::from_u128(3),
        key,
        request_id: "receipt-test",
        correlation_id: None,
    }
}
async fn setup(db: &PgPool, tracking: &str) -> Uuid {
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE sku SET tracking_mode=$1,expiry_required=($1='lot')")
        .bind(tracking)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let input=serde_json::from_value(json!({"partner_id":Uuid::from_u128(5),"business_date":"2026-11-27","due_on":"2026-12-15",
        "lines":[{"sku_id":Uuid::from_u128(6),"warehouse_id":Uuid::from_u128(4),"unit_qty":"6","unit_code":"件","ordered":"6","net_price_per_base":"0.005"}]})).unwrap();
    let order = purchase::create(db, command("order"), input).await.unwrap();
    purchase::confirm(
        db,
        command("confirm"),
        serde_json::from_value(order["id"].clone()).unwrap(),
        1,
    )
    .await
    .unwrap();
    sqlx::query_scalar("SELECT id FROM purchase_order_line")
        .fetch_one(db)
        .await
        .unwrap()
}
fn line(source: Uuid, qty: &str) -> Value {
    json!({"purchase_line_id":source,"warehouse_id":Uuid::from_u128(4),"sku_id":Uuid::from_u128(6),"base_qty":qty})
}
async fn draft(db: &PgPool, key: &str, lines: Vec<Value>) -> Result<Uuid, Error> {
    let input =
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":lines})).unwrap();
    let reply = receipt::create(db, command(key), input).await?;
    Ok(serde_json::from_value(reply["id"].clone()).unwrap())
}

#[sqlx::test(migrations = "../../migrations")]
async fn partial_receipts_replay_and_overreceipt(db: PgPool) {
    let source = setup(&db, "quantity").await;
    let first = draft(&db, "first", vec![line(source, "1"), line(source, "1")])
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        receipt::post(&db, command("post"), first, 1),
        receipt::post(&db, command("post"), first, 1)
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let values:Vec<i64>=sqlx::query_scalar("SELECT t.amount_minor FROM trade_line t JOIN stock_doc_line l ON (l.org_id,l.id)=(t.org_id,t.doc_line_id) ORDER BY l.line_no")
        .fetch_all(&db).await.unwrap();
    assert_eq!(values, [1, 0]);
    let too_many = draft(&db, "over", vec![line(source, "1"), line(source, "4")])
        .await
        .unwrap();
    assert!(matches!(
        receipt::post(&db, command("over-post"), too_many, 1).await,
        Err(Error::State)
    ));
    let (received,balance,cost,events,entries):(String,String,i64,i64,i64)=sqlx::query_as("SELECT l.received::text,b.on_hand::text,b.value,
        (SELECT count(*) FROM outbox),(SELECT count(*) FROM stock_entry) FROM purchase_order_line l CROSS JOIN stock_balance b")
        .fetch_one(&db).await.unwrap();
    assert_eq!(
        (received.as_str(), balance.as_str(), cost, events, entries),
        ("2.000000", "2.000000", 1, 1, 2)
    );
    let left = draft(&db, "remaining", vec![line(source, "4")])
        .await
        .unwrap();
    let right = draft(&db, "competing", vec![line(source, "4")])
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        receipt::post(&db, command("a"), left, 1),
        receipt::post(&db, command("b"), right, 1)
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(Error::State)) | (Err(Error::State), Ok(_))
    ));
    let total:(String,i64,i64)=sqlx::query_as("SELECT on_hand::text,value,(SELECT sum(amount_minor)::bigint FROM trade_line) FROM stock_balance")
        .fetch_one(&db).await.unwrap();
    assert_eq!(total, ("6.000000".into(), 3, 3));
    let envelope: Value = sqlx::query_scalar(
        "SELECT payload FROM outbox WHERE aggregate_id=(SELECT id FROM posting WHERE doc_id=$1)",
    )
    .bind(first)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(envelope["lines"][0]["amount_minor"], "1");
    assert_eq!(envelope["lines"][1]["amount_minor"], "0");
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        receipt::post(&db, command("post"), first, 1).await,
        Err(Error::Hidden)
    ));
}
#[sqlx::test(migrations = "../../migrations")]
async fn serial_and_lot_fields_are_exclusive(db: PgPool) {
    let source = setup(&db, "serial").await;
    let mut one = line(source, "1");
    one["serial_no"] = "0001".into();
    let first = draft(&db, "serial", vec![one.clone()]).await.unwrap();
    receipt::post(&db, command("post"), first, 1).await.unwrap();
    let second = draft(&db, "again", vec![one.clone()]).await.unwrap();
    assert!(matches!(
        receipt::post(&db, command("again-post"), second, 1).await,
        Err(Error::SerialConflict)
    ));
    one["supplier_lot_no"] = "batch".into();
    assert!(matches!(
        draft(&db, "bad", vec![one]).await,
        Err(Error::Invalid)
    ));
    let stored: String = sqlx::query_scalar("SELECT internal_no FROM lot")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, "0001");
}
#[sqlx::test(migrations = "../../migrations")]
async fn unverified_dates_and_recalled_lots_route_to_distinct_buckets(db: PgPool) {
    let source = setup(&db, "lot").await;
    let mut one = line(source, "1");
    one["internal_no"] = "LOT-A".into();
    let first = draft(&db, "lot", vec![one.clone()]).await.unwrap();
    receipt::post(&db, command("post"), first, 1).await.unwrap();
    let second = draft(&db, "lot2", vec![one]).await.unwrap();
    sqlx::query("UPDATE lot SET recall_status='blocked'")
        .execute(&db)
        .await
        .unwrap();
    receipt::post(&db, command("post2"), second, 1)
        .await
        .unwrap();
    let states: Vec<String> =
        sqlx::query_scalar("SELECT quality FROM stock_balance ORDER BY quality")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(states, ["pending", "quarantined"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn lot_verification_needs_pending_stock_and_locks_after_release(db: PgPool) {
    use psi_application::lot::{VerifyDates, verify_dates};
    let source = setup(&db, "lot").await;
    let mut one = line(source, "1");
    one["internal_no"] = "LABEL-01".into();
    let first = draft(&db, "first", vec![one]).await.unwrap();
    receipt::post(&db, command("post"), first, 1).await.unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM lot")
        .fetch_one(&db)
        .await
        .unwrap();
    let mut body = json!({"expected_version":1,"warehouse_id":Uuid::from_u128(4),"produced_on":"2026-11-20",
        "expires_on":"2099-11-27","date_source":"gs1_ai15_derived","date_rule_version":1,
        "best_before_on":"2099-11-25","evidence_ref":"labels/01"});
    let input = |body: &Value| serde_json::from_value::<VerifyDates>(body.clone()).unwrap();
    assert!(matches!(
        verify_dates(&db, command("verify"), id, input(&body)).await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member")
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        verify_dates(&db, command("verify"), id, input(&body)).await,
        Err(Error::Invalid)
    ));
    sqlx::query("UPDATE sku SET rule_version=2,shelf_life_rule=jsonb_build_object('best_before_to_expiry_days',2)").execute(&db).await.unwrap();
    assert!(matches!(
        verify_dates(&db, command("verify"), id, input(&body)).await,
        Err(Error::Version)
    ));
    body["date_rule_version"] = 2.into();
    let (a, b) = tokio::join!(
        verify_dates(&db, command("verify"), id, input(&body)),
        verify_dates(&db, command("verify"), id, input(&body))
    );
    let verified = a.unwrap();
    assert_eq!(verified, b.unwrap());
    assert_eq!(verified["version"], 2);
    let audit:Value=sqlx::query_scalar("SELECT after_summary FROM audit_event WHERE resource_type='lot' AND action='lot.verify_dates'").fetch_one(&db).await.unwrap();
    assert_eq!(audit["evidence_ref"], "labels/01");
    let mut more = line(source, "1");
    more["lot_id"] = json!(id);
    let second = draft(&db, "second", vec![more]).await.unwrap();
    receipt::post(&db, command("post2"), second, 1)
        .await
        .unwrap();
    let buckets: Vec<(String, String)> =
        sqlx::query_as("SELECT quality,on_hand::text FROM stock_balance ORDER BY quality")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        buckets,
        vec![
            ("pending".into(), "1.000000".into()),
            ("qualified".into(), "1.000000".into())
        ]
    );
    assert_eq!(
        verify_dates(&db, command("verify"), id, input(&body))
            .await
            .unwrap(),
        verified
    );
    body["expected_version"] = 3.into();
    assert!(matches!(
        verify_dates(&db, command("changes"), id, input(&body)).await,
        Err(Error::State)
    ));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await
        .unwrap();
    body["expected_version"] = 1.into();
    assert!(matches!(
        verify_dates(&db, command("verify"), id, input(&body)).await,
        Err(Error::Denied)
    ));
}

async fn make_inspection(
    db: &PgPool,
    key: &str,
    source: Uuid,
    qualified: &str,
    quarantined: &str,
) -> Uuid {
    let body = json!({"source_stock_line_id":source,"inspected_at":"2020-01-01T00:00:00Z","result":"分拣完成",
        "qualified_qty":qualified,"quarantined_qty":quarantined,"measured_temp":"-2.50","temperature_unit":"C","evidence_ref":"inspections/photo"});
    let reply = psi_application::inspection::create(
        db,
        command(key),
        serde_json::from_value(body).unwrap(),
    )
    .await
    .unwrap();
    serde_json::from_value(reply["id"].clone()).unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn inspection_splits_cost_and_serializes_source_quota(db: PgPool) {
    use psi_application::inspection::{Action, transition};
    let source = setup(&db, "quantity").await;
    sqlx::query("UPDATE sku SET inspection_required=true")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member")
        .execute(&db)
        .await
        .unwrap();
    let receipt = draft(&db, "first", vec![line(source, "4"), line(source, "2")])
        .await
        .unwrap();
    receipt::post(&db, command("receive"), receipt, 1)
        .await
        .unwrap();
    let original: Uuid = sqlx::query_scalar("SELECT id FROM stock_doc_line WHERE line_no=1")
        .fetch_one(&db)
        .await
        .unwrap();
    let mut entry = json!({"source_stock_line_id":original,"result":"分拣完成",
        "qualified_qty":"2","quarantined_qty":"1"});
    let input = |value: &serde_json::Value| {
        serde_json::from_value::<psi_application::inspection::Create>(value.clone()).unwrap()
    };
    entry["inspected_at"] = json!(chrono::Utc::now() + chrono::Duration::hours(1));
    assert!(matches!(
        psi_application::inspection::create(&db, command("future"), input(&entry)).await,
        Err(Error::InspectionTimeInFuture)
    ));
    entry.as_object_mut().unwrap().remove("inspected_at");
    let started: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&db)
        .await
        .unwrap();
    let defaulted = psi_application::inspection::create(&db, command("a"), input(&entry))
        .await
        .unwrap();
    let a: Uuid = serde_json::from_value(defaulted["id"].clone()).unwrap();
    let server_default: bool = sqlx::query_scalar(
        "SELECT inspected_at BETWEEN $2 AND clock_timestamp() FROM inspection WHERE id=$1",
    )
    .bind(a)
    .bind(started)
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(server_default);
    assert_eq!(
        psi_application::inspection::create(&db, command("a"), input(&entry))
            .await
            .unwrap(),
        defaulted
    );
    let b = make_inspection(&db, "b", original, "2", "1").await;
    let (one, two) = tokio::join!(
        transition(&db, command("pa"), a, 1, Action::Post),
        transition(&db, command("pb"), b, 1, Action::Post)
    );
    let (key, id, ok) = match (one, two) {
        (Ok(x), Err(Error::InspectionQtyExceeded)) => ("pa", a, x),
        (Err(Error::InspectionQtyExceeded), Ok(x)) => ("pb", b, x),
        x => panic!("unexpected inspection results: {x:?}"),
    };
    assert_eq!(ok["lines"].as_array().unwrap().len(), 2);
    assert_eq!(
        transition(&db, command(key), id, 1, Action::Post)
            .await
            .unwrap(),
        ok
    );
    let balances: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT quality,on_hand::text,value FROM stock_balance ORDER BY quality")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        balances,
        vec![
            ("pending".into(), "3.000000".into(), 1),
            ("qualified".into(), "2.000000".into(), 1),
            ("quarantined".into(), "1.000000".into(), 1)
        ]
    );
    let facts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM stock_entry),(SELECT count(*) FROM outbox),(SELECT count(*) FROM inspection_disposition)").fetch_one(&db).await.unwrap();
    assert_eq!(facts, (6, 1, 2));
}

#[sqlx::test(migrations = "../../migrations")]
async fn high_risk_approval_binds_inspector_and_dates(db: PgPool) {
    use psi_application::{
        inspection::{Action, transition},
        lot::verify_dates,
    };
    let source = setup(&db, "lot").await;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,role FROM member CROSS JOIN (VALUES ('quality_inspector'),('quality_supervisor')) v(role)").execute(&db).await.unwrap();
    sqlx::raw_sql("INSERT INTO member(org_id,id,issuer,subject) SELECT org_id,'00000000-0000-0000-0000-000000000010',issuer,'00000000-0000-0000-0000-000000000011' FROM member;
        INSERT INTO member_role SELECT org_id,id,'quality_supervisor' FROM member WHERE subject LIKE '%0011';
        INSERT INTO warehouse_grant SELECT m.org_id,m.id,w.id FROM member m JOIN warehouse w USING(org_id) WHERE m.subject LIKE '%0011'").execute(&db).await.unwrap();
    let supervisor = |key| Command {
        subject: Uuid::from_u128(0x11),
        ..command(key)
    };
    let mut l = line(source, "2");
    l["internal_no"] = "PERISHABLE".into();
    let receipt = draft(&db, "first", vec![l]).await.unwrap();
    receipt::post(&db, command("receive"), receipt, 1)
        .await
        .unwrap();
    let (original, lot): (Uuid, Uuid) = sqlx::query_as("SELECT id,lot_id FROM stock_doc_line")
        .fetch_one(&db)
        .await
        .unwrap();
    let id = make_inspection(&db, "qa", original, "1", "1").await;
    assert!(matches!(
        transition(&db, supervisor("sup"), id, 1, Action::Approve).await,
        Err(Error::State)
    ));
    let mut dates = json!({"expected_version":1,"warehouse_id":Uuid::from_u128(4),"produced_on":"2026-10-01","expires_on":"2099-11-27",
        "date_source":"supplier_label","date_rule_version":1,"evidence_ref":"labels/scan1"});
    verify_dates(
        &db,
        command("dates1"),
        lot,
        serde_json::from_value(dates.clone()).unwrap(),
    )
    .await
    .unwrap();
    assert!(matches!(
        transition(&db, command("self"), id, 1, Action::Approve).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        transition(&db, command("early"), id, 1, Action::Post).await,
        Err(Error::State)
    ));
    transition(&db, supervisor("sup"), id, 1, Action::Approve)
        .await
        .unwrap();
    dates["expected_version"] = 2.into();
    dates["evidence_ref"] = "labels/scan2".into();
    verify_dates(
        &db,
        command("dates2"),
        lot,
        serde_json::from_value(dates).unwrap(),
    )
    .await
    .unwrap();
    assert!(matches!(
        transition(&db, command("old"), id, 2, Action::Post).await,
        Err(Error::State)
    ));
    transition(&db, supervisor("updated"), id, 2, Action::Approve)
        .await
        .unwrap();
    sqlx::query("UPDATE lot SET recall_status='blocked'")
        .execute(&db)
        .await
        .unwrap();
    assert!(matches!(
        transition(&db, command("post"), id, 3, Action::Post).await,
        Err(Error::State)
    ));
    sqlx::query("UPDATE lot SET recall_status='clear'")
        .execute(&db)
        .await
        .unwrap();
    transition(&db, command("post"), id, 3, Action::Post)
        .await
        .unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT date_locked_at IS NOT NULL FROM lot")
            .fetch_one(&db)
            .await
            .unwrap()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn finance_replies_match_the_entire_posting_and_preserve_stock(db: PgPool) {
    use psi_jobs::replies::apply_next;
    let source = setup(&db, "quantity").await;
    let org = command("").org;
    for mode in ["wrong_amount", "rejected", "booked"] {
        let id = draft(&db, mode, vec![line(source, "1"), line(source, "1")])
            .await
            .unwrap();
        let posting = receipt::post(&db, command(mode), id, 1).await.unwrap();
        let posting: Uuid = serde_json::from_value(posting["posting_id"].clone()).unwrap();
        let rows:Vec<(Uuid,i64)>=sqlx::query_as("SELECT doc_line_id,amount_minor FROM trade_line WHERE posting_id=$1 ORDER BY doc_line_id").bind(posting).fetch_all(&db).await.unwrap();
        let mut entries = Vec::new();
        for (index, (id, amount)) in rows.into_iter().enumerate() {
            let amount = amount + i64::from(mode == "wrong_amount" && index == 1);
            entries.push(json!({"line_id":id,"amount_minor":amount.to_string(),"currency":"CNY","entry_type":"receipt",
                "entry_id":Uuid::now_v7(),"booked_at":"2026-01-01T00:00:00Z"}));
        }
        let mut payload = json!({"posting_id":posting,"aggregate_version":1,"entries":entries});
        let event_type = if mode == "rejected" {
            payload = json!({"posting_id":posting,"aggregate_version":1,"code":"PARTNER_MISMATCH","message":"往来单位不匹配",
                "rejected_at":"2026-01-01T00:00:00Z","line_id":null});
            "FinanceEntryRejected.v1"
        } else {
            "FinanceEntryPosted.v1"
        };
        sqlx::query("INSERT INTO consumer_inbox(org_id,event_id,producer,aggregate_id,aggregate_version,event_type,occurred_at,correlation_id,payload,envelope_hash)
            VALUES($1,$2,'finance',$3,2,$4,now(),'finance-test',$5,sha256(convert_to($5::jsonb::text,'UTF8')))")
            .bind(org).bind(Uuid::now_v7()).bind(posting).bind(event_type).bind(&payload).execute(&db).await.unwrap();
        assert!(!apply_next(&db).await.unwrap());
        sqlx::query("INSERT INTO consumer_inbox(org_id,event_id,producer,aggregate_id,aggregate_version,event_type,occurred_at,correlation_id,payload,envelope_hash)
            VALUES($1,$2,'finance',$3,1,$4,now(),'finance-test',$5,sha256(convert_to($5::jsonb::text,'UTF8')))")
            .bind(org).bind(Uuid::now_v7()).bind(posting).bind(event_type).bind(&payload).execute(&db).await.unwrap();
        let (a, b) = tokio::join!(apply_next(&db), apply_next(&db));
        assert!(a.unwrap() | b.unwrap());
        let (state,applied,mapped):(String,i64,i64)=sqlx::query_as("SELECT t.finance_status,p.applied_version,
            (SELECT count(*) FROM trade_line l WHERE l.posting_id=t.posting_id AND l.finance_entry_id IS NOT NULL)
            FROM trade_posting t JOIN consumer_inbox_progress p ON p.org_id=t.org_id AND p.aggregate_id=t.posting_id WHERE t.posting_id=$1")
            .bind(posting).fetch_one(&db).await.unwrap();
        match mode {
            "wrong_amount" => assert_eq!((state.as_str(), applied, mapped), ("pending", 0, 0)),
            "rejected" => assert_eq!((state.as_str(), applied, mapped), ("needs_review", 1, 0)),
            _ => assert_eq!((state.as_str(), applied, mapped), ("booked", 1, 2)),
        }
        // A malformed successor becomes a rejected inbox row only after its predecessor is applied.
        while apply_next(&db).await.unwrap() {}
    }
    let totals: (String, i64, i64) = sqlx::query_as(
        "SELECT on_hand::text,value,(SELECT count(*) FROM stock_entry) FROM stock_balance",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(totals, ("6.000000".into(), 3, 6));
}

#[sqlx::test(migrations = "../../migrations")]
async fn inspection_costs_use_the_original_bucket_for_both_portions(db: PgPool) {
    use psi_application::inspection::{Action, transition};
    let src = setup(&db, "quantity").await;
    sqlx::query("UPDATE sku SET inspection_required=true")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member")
        .execute(&db)
        .await
        .unwrap();
    let doc = draft(&db, "three", vec![line(src, "3")]).await.unwrap();
    receipt::post(&db, command("receive"), doc, 1)
        .await
        .unwrap();
    let source = sqlx::query_scalar("SELECT id FROM stock_doc_line")
        .fetch_one(&db)
        .await
        .unwrap();
    let i = make_inspection(&db, "two", source, "1", "1").await;
    transition(&db, command("two"), i, 1, Action::Post)
        .await
        .unwrap();
    let amounts: Vec<(String, i64)> =
        sqlx::query_as("SELECT quality,value FROM stock_balance ORDER BY quality")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        amounts,
        vec![
            ("pending".into(), 1),
            ("qualified".into(), 1),
            ("quarantined".into(), 0)
        ]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_return_separates_payable_and_bucket_cost_and_preserves_reservations(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::returns::{self, Kind};
    let source = setup(&db, "quantity").await;
    let rd = draft(&db, "receipt", vec![line(source, "4")])
        .await
        .unwrap();
    receipt::post(&db, command("received"), rd, 1)
        .await
        .unwrap();
    let (orig, bucket): (Uuid, Uuid) =
        sqlx::query_as("SELECT doc_line_id,bucket_id FROM stock_entry")
            .fetch_one(&db)
            .await?;
    // Existing inventory acquired at a different price shares the same physical bucket.
    sqlx::query("UPDATE stock_balance SET on_hand=8,value=9600,reserved=7 WHERE id=$1")
        .bind(bucket)
        .execute(&db)
        .await?;
    let row = json!({"warehouse_id":Uuid::from_u128(4),"sku_id":Uuid::from_u128(6),"original_line_id":orig,"bucket_id":bucket,"base_qty":"1"});
    let body =
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":[row,row]})).unwrap();
    let d = returns::create(&db, command("return"), Kind::Purchase, body)
        .await
        .unwrap();
    let doc = serde_json::from_value(d["id"].clone()).unwrap();
    // A draft from before warehouse maintenance must still be checked at posting.
    sqlx::query("UPDATE warehouse SET enabled=false WHERE id=$1")
        .bind(Uuid::from_u128(4))
        .execute(&db)
        .await?;
    assert!(matches!(
        returns::post(&db, command("post"), Kind::Purchase, doc, 1).await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE warehouse SET enabled=true WHERE id=$1")
        .bind(Uuid::from_u128(4))
        .execute(&db)
        .await?;
    assert!(matches!(
        returns::post(&db, command("post"), Kind::Purchase, doc, 1).await,
        Err(Error::Insufficient)
    ));
    let unchanged: (i64, i64, i64) = sqlx::query_as(
        "SELECT on_hand::bigint,value,(SELECT count(*) FROM posting) FROM stock_balance",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(unchanged, (8, 9600, 1));
    sqlx::query("UPDATE stock_balance SET reserved=6")
        .execute(&db)
        .await?;
    let posted = returns::post(&db, command("post"), Kind::Purchase, doc, 1)
        .await
        .unwrap();
    assert_eq!(
        posted,
        returns::post(&db, command("post"), Kind::Purchase, doc, 1)
            .await
            .unwrap()
    );
    let lines:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT l.amount_minor,l.cost_minor,e.delta_value FROM trade_line l JOIN stock_entry e USING(org_id,doc_line_id)
        JOIN stock_doc_line s ON s.org_id=l.org_id AND s.id=l.doc_line_id WHERE l.original_line_id=$1 ORDER BY s.line_no").bind(orig).fetch_all(&db).await?;
    assert_eq!(lines, [(1, 1200, -1200), (0, 1200, -1200)]);
    let final_state:(i64,i64,i64,i64)=sqlx::query_as("SELECT on_hand::bigint,value,reserved::bigint,(SELECT received::bigint FROM purchase_order_line) FROM stock_balance").fetch_one(&db).await?;
    assert_eq!(final_state, (6, 7200, 6, 4));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn pending_return_and_inspection_share_the_same_source_allowance(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::{
        inspection::{Action, transition},
        returns::{self, Kind},
    };
    let source = setup(&db, "quantity").await;
    sqlx::query("UPDATE sku SET inspection_required=true")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member")
        .execute(&db)
        .await?;
    let rd = draft(&db, "receipt", vec![line(source, "3"), line(source, "3")])
        .await
        .unwrap();
    receipt::post(&db, command("post"), rd, 1).await.unwrap();
    let (orig,bucket):(Uuid,Uuid)=sqlx::query_as("SELECT e.doc_line_id,e.bucket_id FROM stock_entry e JOIN stock_doc_line l ON l.id=e.doc_line_id WHERE l.line_no=1").fetch_one(&db).await?;
    let body=serde_json::from_value(json!({"business_date":"2026-11-27","lines":[{
        "warehouse_id":Uuid::from_u128(4),"sku_id":Uuid::from_u128(6),"original_line_id":orig,"bucket_id":bucket,"base_qty":"2"}]})).unwrap();
    let d = returns::create(&db, command("return"), Kind::Purchase, body)
        .await
        .unwrap();
    let doc = serde_json::from_value(d["id"].clone()).unwrap();
    let ins = make_inspection(&db, "qc", orig, "2", "0").await;
    let (a, b) = tokio::join!(
        returns::post(&db, command("r-post"), Kind::Purchase, doc, 1),
        transition(&db, command("q-post"), ins, 1, Action::Post)
    );
    assert!(
        matches!(
            (&a, &b),
            (Ok(_), Err(Error::InspectionQtyExceeded)) | (Err(Error::ReturnExceeded), Ok(_))
        ),
        "{a:?} {b:?}"
    );
    let remaining: String = sqlx::query_scalar("SELECT remaining_pending_qty($1,$2)::qty::text")
        .bind(Uuid::from_u128(1))
        .bind(orig)
        .fetch_one(&db)
        .await?;
    assert_eq!(remaining, "1.000000");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn supplier_return_uses_current_weighted_cost_and_original_purchase_price(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::returns::{self, Kind};
    setup(&db, "quantity").await;
    let mut receipt_line = Uuid::nil();
    let mut bucket = Uuid::nil();
    for price in ["10", "14"] {
        let body = json!({"partner_id":Uuid::from_u128(5),"business_date":"2026-11-27","due_on":"2026-12-15","lines":[{
            "sku_id":Uuid::from_u128(6),"warehouse_id":Uuid::from_u128(4),"unit_code":"件","unit_qty":"10","ordered":"10","net_price_per_base":price}]});
        let po = purchase::create(&db, command(price), serde_json::from_value(body).unwrap())
            .await
            .unwrap();
        let id = serde_json::from_value(po["id"].clone()).unwrap();
        purchase::confirm(&db, command(price), id, 1).await.unwrap();
        let order_line = sqlx::query_scalar("SELECT id FROM purchase_order_line WHERE order_id=$1")
            .bind(id)
            .fetch_one(&db)
            .await?;
        let doc = draft(&db, price, vec![line(order_line, "10")])
            .await
            .unwrap();
        receipt::post(&db, command(price), doc, 1).await.unwrap();
        (receipt_line, bucket) =
            sqlx::query_as("SELECT doc_line_id,bucket_id FROM stock_entry WHERE doc_id=$1")
                .bind(doc)
                .fetch_one(&db)
                .await?;
    }
    let ret=serde_json::from_value(json!({"business_date":"2026-11-27","lines":[{"original_line_id":receipt_line,"bucket_id":bucket,
        "sku_id":Uuid::from_u128(6),"warehouse_id":Uuid::from_u128(4),"base_qty":"1"}]})).unwrap();
    let saved = returns::create(&db, command("ret"), Kind::Purchase, ret)
        .await
        .unwrap();
    let doc = serde_json::from_value(saved["id"].clone()).unwrap();
    returns::post(&db, command("ret"), Kind::Purchase, doc, 1)
        .await
        .unwrap();
    let facts:(i64,i64,i64,i64)=sqlx::query_as("SELECT l.amount_minor,l.cost_minor,b.on_hand::bigint,b.value FROM trade_line l,stock_balance b
        WHERE l.doc_id=$1 AND b.id=$2").bind(doc).bind(bucket).fetch_one(&db).await?;
    assert_eq!(facts, (1400, 1200, 19, 22800));
    let masked: Value = sqlx::query_scalar(include_str!("../../http/sql/return_lines.sql"))
        .bind(Uuid::from_u128(1))
        .bind(Uuid::from_u128(2))
        .bind(doc)
        .fetch_one(&db)
        .await?;
    assert!(masked.get("cost_minor").is_none() && masked.get("variance_minor").is_none());
    sqlx::query("UPDATE member SET cost_access=true")
        .execute(&db)
        .await?;
    let detail: Value = sqlx::query_scalar(include_str!("../../http/sql/return_lines.sql"))
        .bind(Uuid::from_u128(1))
        .bind(Uuid::from_u128(2))
        .bind(doc)
        .fetch_one(&db)
        .await?;
    assert_eq!(detail["variance_minor"], "200");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_remainder_close_and_reopen_control_future_receipts(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::order::{self, Action, Kind};
    let line_id = setup(&db, "quantity").await;
    let order: Uuid = sqlx::query_scalar("SELECT order_id FROM purchase_order_line WHERE id=$1")
        .bind(line_id)
        .fetch_one(&db)
        .await?;
    let rd = draft(&db, "recv", vec![line(line_id, "2")]).await.unwrap();
    receipt::post(&db, command("posted"), rd, 1).await.unwrap();
    let pending = draft(&db, "later", vec![line(line_id, "2")]).await.unwrap();
    let body = |v| order::Change {
        expected_version: v,
        reason: "供应商停供".into(),
        line_ids: Some(vec![line_id]),
        quantity: None,
    };
    let closed = order::change(
        &db,
        command("close"),
        Kind::Purchase,
        order,
        Action::CloseRemainder,
        body(3),
    )
    .await
    .unwrap();
    assert_eq!(closed["lines"][0]["closed"], "4.000000");
    assert!(matches!(
        receipt::post(&db, command("later-post"), pending, 1).await,
        Err(Error::State)
    ));
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_supervisor' FROM member")
        .execute(&db)
        .await?;
    let opened = order::change(
        &db,
        command("reopen"),
        Kind::Purchase,
        order,
        Action::Reopen,
        body(4),
    )
    .await
    .unwrap();
    assert_eq!(opened["lines"][0]["quantity"], "4.000000");
    assert_eq!(opened["lines"][0]["closed"], "0.000000");
    receipt::post(&db, command("later-post"), pending, 1)
        .await
        .unwrap();
    let facts:(i64,i64,i64)=sqlx::query_as("SELECT received::bigint,closed::bigint,(SELECT count(*) FROM outbox) FROM purchase_order_line").fetch_one(&db).await?;
    assert_eq!(facts, (4, 0, 2));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn purchase_close_checks_only_selected_warehouses_and_cancel_checks_all(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::order::{self, Action, Kind};
    setup(&db, "quantity").await;
    let u = Uuid::from_u128;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,'B','第二仓','Asia/Shanghai','saleable')")
        .bind(u(1)).bind(u(40)).execute(&db).await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(2))
        .bind(u(40))
        .execute(&db)
        .await?;
    let row = |w| json!({"warehouse_id":w,"sku_id":u(6),"unit_code":"件","unit_qty":"3","ordered":"3","net_price_per_base":"9.99"});
    let body=serde_json::from_value(json!({"partner_id":u(5),"business_date":"2026-11-27","due_on":"2026-12-27","lines":[row(u(4)),row(u(40))]})).unwrap();
    let po = purchase::create(&db, command("mixed"), body).await.unwrap();
    let doc = serde_json::from_value(po["id"].clone()).unwrap();
    purchase::confirm(&db, command("confirm-mixed"), doc, 1)
        .await
        .unwrap();
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM purchase_order_line WHERE order_id=$1 ORDER BY line_no")
            .bind(doc)
            .fetch_all(&db)
            .await?;
    sqlx::query("DELETE FROM warehouse_grant WHERE warehouse_id=$1")
        .bind(u(40))
        .execute(&db)
        .await?;
    let change = |lines| order::Change {
        expected_version: 2,
        line_ids: lines,
        quantity: None,
        reason: "分仓关闭余量".into(),
    };
    assert!(matches!(
        order::change(
            &db,
            command("all"),
            Kind::Purchase,
            doc,
            Action::Cancel,
            change(None)
        )
        .await,
        Err(Error::Hidden)
    ));
    assert!(matches!(
        order::change(
            &db,
            command("other"),
            Kind::Purchase,
            doc,
            Action::CloseRemainder,
            change(Some(vec![ids[1]]))
        )
        .await,
        Err(Error::Hidden)
    ));
    let closed = order::change(
        &db,
        command("own"),
        Kind::Purchase,
        doc,
        Action::CloseRemainder,
        change(Some(vec![ids[0]])),
    )
    .await
    .unwrap();
    assert_eq!(closed["status"], "confirmed");
    let amounts: Vec<i64> = sqlx::query_scalar(
        "SELECT closed::bigint FROM purchase_order_line WHERE order_id=$1 ORDER BY line_no",
    )
    .bind(doc)
    .fetch_all(&db)
    .await?;
    assert_eq!(amounts, [3, 0]);
    sqlx::query("DELETE FROM warehouse_grant WHERE warehouse_id=$1")
        .bind(u(4))
        .execute(&db)
        .await?;
    assert!(matches!(
        order::change(
            &db,
            command("own"),
            Kind::Purchase,
            doc,
            Action::CloseRemainder,
            change(Some(vec![ids[0]]))
        )
        .await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn reversing_split_inspection_restores_only_its_source_quota(db: PgPool) -> sqlx::Result<()> {
    use psi_application::{inspection, reversal};
    let po_line = setup(&db, "quantity").await;
    sqlx::raw_sql("UPDATE sku SET inspection_required=true;
        INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member;
        INSERT INTO member(org_id,id,issuer,subject)
        SELECT org_id,'00000000-0000-0000-0000-000000000010',issuer,'00000000-0000-0000-0000-000000000011' FROM member;
        INSERT INTO member_role SELECT org_id,id,'warehouse_supervisor' FROM member WHERE subject LIKE '%0011';
        INSERT INTO warehouse_grant SELECT m.org_id,m.id,w.id FROM member m JOIN warehouse w USING(org_id) WHERE m.subject LIKE '%0011'")
        .execute(&db).await?;
    let received = draft(
        &db,
        "receive-A-B",
        vec![line(po_line, "3"), line(po_line, "3")],
    )
    .await
    .unwrap();
    receipt::post(&db, command("book-receipt"), received, 1)
        .await
        .unwrap();
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM stock_doc_line WHERE doc_id=$1 ORDER BY line_no")
            .bind(received)
            .fetch_all(&db)
            .await?;
    let a = make_inspection(&db, "inspect-A", ids[0], "3", "0").await;
    let b = make_inspection(&db, "inspect-B", ids[1], "2", "1").await;
    inspection::transition(&db, command("book-A"), a, 1, inspection::Action::Post)
        .await
        .unwrap();
    let split = inspection::transition(&db, command("book-B"), b, 1, inspection::Action::Post)
        .await
        .unwrap();
    let create = reversal::Draft {
        replacement: None,
        original_posting_id: serde_json::from_value(split["posting_id"].clone()).unwrap(),
        original_line_ids: None,
        expected_opening_version: None,
        reason: "重新复检".into(),
        business_date: "2026-11-27".parse().unwrap(),
        evidence_ref: None,
    };
    let rev = reversal::create(&db, command("reverse-B"), create)
        .await
        .unwrap();
    let rev: Uuid = serde_json::from_value(rev["id"].clone()).unwrap();
    let review = |expected_version| reversal::Decision {
        expected_version,
        reason: None,
    };
    let reviewer = Command {
        subject: Uuid::from_u128(0x11),
        ..command("review")
    };
    reversal::act(&db, reviewer, rev, reversal::Action::Approve, review(1))
        .await
        .unwrap();
    let (_, posted) = reversal::act(&db, command("undo"), rev, reversal::Action::Post, review(3))
        .await
        .unwrap();
    let posting: Uuid = serde_json::from_value(posted["posting_id"].clone()).unwrap();
    let facts:(i64,i64,i64,i64)=sqlx::query_as("SELECT remaining_pending_qty($1,$2)::bigint,remaining_pending_qty($1,$3)::bigint,
        (SELECT count(*) FROM stock_entry WHERE posting_id=$4),(SELECT count(*) FROM inspection_disposition WHERE inspection_id=$5)")
        .bind(command("").org).bind(ids[0]).bind(ids[1]).bind(posting).bind(b).fetch_one(&db).await?;
    assert_eq!(facts, (0, 3, 4, 2));
    let balances: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT quality,on_hand::bigint,value FROM stock_balance ORDER BY quality")
            .fetch_all(&db)
            .await?;
    assert_eq!(
        balances,
        [
            (String::from("pending"), 3, 1),
            (String::from("qualified"), 3, 2),
            (String::from("quarantined"), 0, 0)
        ]
    );
    let replacement = make_inspection(&db, "repeat-B", ids[1], "2", "1").await;
    inspection::transition(
        &db,
        command("book-repeat"),
        replacement,
        1,
        inspection::Action::Post,
    )
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT remaining_pending_qty($1,$2)::bigint")
            .bind(command("").org)
            .bind(ids[1])
            .fetch_one(&db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn retry_binds_the_rejected_generation_even_after_archival(db: PgPool) -> sqlx::Result<()> {
    use psi_application::trade::{Retry, retry};
    let source = setup(&db, "quantity").await;
    let org = command("").org;
    let doc = draft(&db, "receive", vec![line(source, "1"), line(source, "1")])
        .await
        .unwrap();
    let receipt = receipt::post(&db, command("book"), doc, 1).await.unwrap();
    let posting: Uuid = serde_json::from_value(receipt["posting_id"].clone()).unwrap();
    let rejection = Uuid::now_v7();
    let original: Uuid =
        sqlx::query_scalar("SELECT current_event_id FROM trade_posting WHERE posting_id=$1")
            .bind(posting)
            .fetch_one(&db)
            .await?;
    let refusal = json!({"posting_id":posting,"aggregate_version":1,"code":"TRADE_INVALID","message":"交付资料不完整","rejected_at":"2026-11-27T01:00:00Z"});
    sqlx::query("INSERT INTO consumer_inbox(org_id,event_id,producer,aggregate_id,aggregate_version,event_type,occurred_at,correlation_id,payload,envelope_hash)
        VALUES($1,$2,'finance',$3,1,'FinanceEntryRejected.v1',now(),'refusal',$4,sha256(convert_to($4::jsonb::text,'UTF8')))")
        .bind(org).bind(rejection).bind(posting).bind(refusal).execute(&db).await?;
    assert!(psi_jobs::replies::apply_next(&db).await?);
    sqlx::query("UPDATE outbox SET delivered_at=now(),archived_at=now(),archive_ref='archive/v1',payload=NULL WHERE event_id=$1").bind(original).execute(&db).await?;
    sqlx::query("UPDATE consumer_inbox SET archived_at=now(),archive_ref='archive/rejection',payload=NULL WHERE producer='finance' AND event_id=$1").bind(rejection).execute(&db).await?;
    let input = |anchor| Retry {
        expected_version: 1,
        rejected_event_id: anchor,
        reason: "与财务复核交付日期".into(),
        due_on: Some("2027-02-01".parse().unwrap()),
    };
    assert!(matches!(
        retry(&db, command("wrong"), posting, input(original)).await,
        Err(Error::State)
    ));
    let (a, b) = tokio::join!(
        retry(&db, command("first"), posting, input(rejection)),
        retry(&db, command("second"), posting, input(rejection))
    );
    let (key, body) = match (a, b) {
        (Ok(body), Err(Error::Version)) => ("first", body),
        (Err(Error::Version), Ok(body)) => ("second", body),
        other => panic!("unexpected retry results: {other:?}"),
    };
    assert_eq!(
        retry(&db, command(key), posting, input(rejection))
            .await
            .unwrap(),
        body
    );
    let refreshed: Value = sqlx::query_scalar(
        "SELECT payload FROM outbox WHERE aggregate_id=$1 AND aggregate_version=2",
    )
    .bind(posting)
    .fetch_one(&db)
    .await?;
    assert_eq!(refreshed["due_on"], "2027-02-01");
    assert_eq!(refreshed["rejected_event_id"], json!(rejection));
    assert_eq!(refreshed["lines"][0]["amount_minor"], "1");
    assert_eq!(refreshed["lines"][1]["amount_minor"], "0");
    assert_eq!(body["previous_event_id"], json!(original));
    let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM stock_entry),(SELECT count(*) FROM outbox),
        (SELECT count(*) FROM audit_event WHERE action='trade.retry'),(SELECT finance_reply_version FROM trade_posting WHERE posting_id=$1)")
        .bind(posting).fetch_one(&db).await?;
    assert_eq!(counts, (2, 2, 1, 1));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        retry(&db, command(key), posting, input(rejection)).await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn archives_preserve_verified_terminal_events_and_skip_changed_payloads(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_jobs::archive::archive_next;
    let source = setup(&db, "quantity").await;
    let mut events = Vec::new();
    for key in ["usable", "corrupted", "undelivered"] {
        let doc = draft(&db, key, vec![line(source, "1")]).await.unwrap();
        receipt::post(&db, command(key), doc, 1).await.unwrap();
        let event: Uuid =
            sqlx::query_scalar("SELECT current_event_id FROM trade_posting WHERE doc_id=$1")
                .bind(doc)
                .fetch_one(&db)
                .await?;
        events.push(event);
    }
    sqlx::query("UPDATE outbox SET delivered_at=now()-interval '91 days' WHERE event_id=ANY($1)")
        .bind(&events[..2])
        .execute(&db)
        .await?;
    sqlx::query("UPDATE outbox SET payload=jsonb_set(payload,'{currency}','\"invalid\"'::jsonb) WHERE event_id=$1").bind(events[1]).execute(&db).await?;
    let (one, two) = tokio::join!(archive_next(&db), archive_next(&db));
    assert!(one? ^ two?);
    assert!(!archive_next(&db).await?);
    let archived:Vec<Uuid>=sqlx::query_scalar("SELECT o.event_id FROM outbox o JOIN psi_archive.outbox a USING(org_id,event_id)
        WHERE o.payload IS NULL AND o.envelope_hash=a.envelope_hash
        AND o.envelope_hash=psi_event_digest(o.event_id,o.event_type,o.org_id,o.aggregate_id,o.aggregate_version,o.occurred_at,o.correlation_id,a.payload)")
        .fetch_all(&db).await?;
    assert_eq!(archived, [events[0]]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM outbox WHERE payload IS NOT NULL")
            .fetch_one(&db)
            .await?,
        2
    );
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn rejected_trade_cannot_be_replaced_and_retried_concurrently(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::{reversal, trade};
    let source = setup(&db, "quantity").await;
    let org = command("").org;
    let doc = draft(&db, "receive", vec![line(source, "2")])
        .await
        .unwrap();
    let posted = receipt::post(&db, command("receive-post"), doc, 1)
        .await
        .unwrap();
    let posting: Uuid = serde_json::from_value(posted["posting_id"].clone()).unwrap();
    let rejection = Uuid::now_v7();
    let refusal = json!({"posting_id":posting,"aggregate_version":1,"code":"TRADE_INVALID","message":"拒账","rejected_at":"2026-11-27T01:00:00Z"});
    sqlx::query("INSERT INTO consumer_inbox(org_id,event_id,producer,aggregate_id,aggregate_version,event_type,occurred_at,correlation_id,payload,envelope_hash)
        VALUES ($1,$2,'finance',$3,1,'FinanceEntryRejected.v1',now(),'refusal',$4,sha256(convert_to($4::jsonb::text,'UTF8')))")
        .bind(org).bind(rejection).bind(posting).bind(refusal).execute(&db).await?;
    assert!(psi_jobs::replies::apply_next(&db).await?);
    let reviewer = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,'https://issuer.test',$3)",
    )
    .bind(org)
    .bind(reviewer)
    .bind(reviewer.to_string())
    .execute(&db)
    .await?;
    sqlx::query("INSERT INTO member_role VALUES($1,$2,'warehouse_supervisor')")
        .bind(org)
        .bind(reviewer)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO warehouse_grant SELECT org_id,$2,id FROM warehouse WHERE org_id=$1")
        .bind(org)
        .bind(reviewer)
        .execute(&db)
        .await?;
    let draft=serde_json::from_value(json!({"original_posting_id":posting,"business_date":"2026-11-27","reason":"收货数量更正",
        "replacement":{"expected_version":1,"rejected_event_id":rejection,"corrected":{"kind":"receipt","document":{
            "business_date":"2026-11-27","lines":[line(source,"3")]}}}})).unwrap();
    let doc = reversal::create(&db, command("correction"), draft)
        .await
        .unwrap();
    let correction = serde_json::from_value(doc["id"].clone()).unwrap();
    let decision = |v| reversal::Decision {
        expected_version: v,
        reason: None,
    };
    let supervisor = Command {
        subject: reviewer,
        ..command("review")
    };
    reversal::act(
        &db,
        supervisor,
        correction,
        reversal::Action::Approve,
        decision(1),
    )
    .await
    .unwrap();
    assert!(matches!(
        reversal::act(
            &db,
            command("replace"),
            correction,
            reversal::Action::Post,
            decision(3)
        )
        .await,
        Err(Error::State)
    ));
    sqlx::query("UPDATE rejected_trade_correction SET proof_status='verified',checked_at=now(),source_watermark=pg_current_snapshot()::text WHERE org_id=$1 AND doc_id=$2")
        .bind(org).bind(correction).execute(&db).await?;
    let retry = trade::Retry {
        expected_version: 1,
        rejected_event_id: rejection,
        reason: "交付资料修正".into(),
        due_on: None,
    };
    let (replace, retry) = tokio::join!(
        reversal::act(
            &db,
            command("replace"),
            correction,
            reversal::Action::Post,
            decision(3)
        ),
        trade::retry(&db, command("retry"), posting, retry)
    );
    let expected = match (replace, retry) {
        (Ok((200, result)), Err(Error::State)) => {
            assert!(result["replacement_posting_id"].is_string());
            (3, 3, 2)
        }
        (Err(Error::State), Ok(result)) => {
            assert_eq!(result["aggregate_version"], 2);
            (2, 1, 2)
        }
        other => panic!("unexpected competing commands {other:?}"),
    };
    let facts:(i32,i64,i64)=sqlx::query_as("SELECT (select received::integer from purchase_order_line),(select count(*) from stock_entry),(select count(*) from outbox)").fetch_one(&db).await?;
    assert_eq!(facts, expected);
    Ok(())
}
