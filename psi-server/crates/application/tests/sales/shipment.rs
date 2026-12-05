use super::{bucket, cmd, confirmed, draft, pick, req, setup, u};
use psi_application::{command::Error, sales, shipment};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn warehouse_role(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member")
        .execute(db)
        .await?;
    Ok(())
}
async fn shipment_doc(db: &PgPool, key: &str, reservations: &[Uuid]) -> Uuid {
    let rows = reservations
        .iter()
        .map(|r| json!({"reservation_id":r,"warehouse_id":u(4),"sku_id":u(6),"base_qty":"1"}))
        .collect::<Vec<_>>();
    let body = json!({"business_date":"2026-11-27","lines":rows});
    let saved = shipment::create(db, cmd(key), serde_json::from_value(body.clone()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        saved,
        shipment::create(db, cmd(key), serde_json::from_value(body).unwrap())
            .await
            .unwrap()
    );
    serde_json::from_value(saved["shipment_id"].clone()).unwrap()
}
async fn ship(db: &PgPool, key: &str, doc: Uuid, picks: &[Value]) -> Result<Value, Error> {
    shipment::post(
        db,
        cmd(key),
        doc,
        serde_json::from_value(json!({"expected_version":1,"lines":picks})).unwrap(),
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn partial_shipments_reconcile_cost_price_and_idempotent_receipts(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "quantity", 3, None, "2026-01-01").await?;
    sqlx::query("UPDATE stock_balance SET value=1")
        .execute(&db)
        .await?;
    let mut order = draft("3");
    order.lines[0].order.net_price_per_base = "0.005".into();
    let order = sales::create(&db, cmd("sale"), order).await.unwrap();
    let id = serde_json::from_value(order["id"].clone()).unwrap();
    sales::confirm(&db, cmd("confirm"), id, 1).await.unwrap();
    let line = sqlx::query_scalar("SELECT id FROM sales_order_line")
        .fetch_one(&db)
        .await?;
    let r = pick(
        &sales::reserve(&db, cmd("reserve"), id, req(line, 2, "3"))
            .await
            .unwrap(),
        0,
    );
    let doc = shipment_doc(&db, "first", &[r, r]).await;
    let lines: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM stock_doc_line WHERE doc_id=$1 ORDER BY line_no")
            .bind(doc)
            .fetch_all(&db)
            .await?;
    let picks = vec![
        json!({"line_id":lines[1],"reservation_id":r,"actual_qty":"1"}),
        json!({"line_id":lines[0],"reservation_id":r,"actual_qty":"1"}),
    ];
    let mut invalid = picks.clone();
    invalid[0]["actual_qty"] = json!("3");
    assert!(matches!(
        ship(&db, "commit", doc, &invalid).await,
        Err(Error::Insufficient)
    ));
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM posting),(SELECT count(*) FROM outbox),reserved::bigint FROM stock_balance").fetch_one(&db).await?;
    assert_eq!(counts, (0, 0, 3));
    // The second issue fails after the first has written its ledger leg in the transaction.
    let mut wrong_units = picks.clone();
    wrong_units[0]["unit_qty"] = json!("2");
    assert!(matches!(
        ship(&db, "commit", doc, &wrong_units).await,
        Err(Error::Invalid)
    ));
    let after:(i64,i64,i64,i64)=sqlx::query_as("SELECT on_hand::bigint,reserved::bigint,value,(SELECT count(*) FROM stock_entry) FROM stock_balance").fetch_one(&db).await?;
    assert_eq!(after, (3, 3, 1, 0));
    let (a, b) = tokio::join!(
        ship(&db, "commit", doc, &picks),
        ship(&db, "commit", doc, &picks)
    );
    let receipt = a.unwrap();
    assert_eq!(b.unwrap(), receipt);
    assert!(matches!(
        ship(&db, "commit", doc, &invalid).await,
        Err(Error::Conflict)
    ));
    let before: (i64, i64, i64) =
        sqlx::query_as("SELECT on_hand::bigint,reserved::bigint,value FROM stock_balance")
            .fetch_one(&db)
            .await?;
    assert_eq!(before, (1, 1, 0));
    let rows:Vec<(i64,i64)>=sqlx::query_as("SELECT t.amount_minor,t.cost_minor FROM trade_line t JOIN stock_doc_line l ON l.id=t.doc_line_id ORDER BY l.line_no").fetch_all(&db).await?;
    assert_eq!(rows, [(1, 0), (0, 1)]);
    let final_doc = shipment_doc(&db, "last", &[r]).await;
    let picks = vec![json!({"reservation_id":r,"actual_qty":"1"})];
    ship(&db, "final", final_doc, &picks).await.unwrap();
    let final_state:(i64,i64,i64,i64,i64,String)=sqlx::query_as("SELECT b.on_hand::bigint,b.reserved::bigint,b.value,
        (SELECT sum(amount_minor)::bigint FROM trade_line),(SELECT count(*) FROM outbox),r.state FROM stock_balance b,reservation r").fetch_one(&db).await?;
    assert_eq!(final_state, (0, 0, 0, 2, 2, "consumed".into()));
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        ship(&db, "final", final_doc, &picks).await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn changed_lot_blocks_entire_shipment_and_requires_new_pick(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "lot", true).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "A", 1, Some("2090-03-10"), "2026-01-01").await?;
    bucket(&db, 11, "B", 1, Some("2090-03-11"), "2026-01-02").await?;
    let (order, line) = confirmed(&db, "sale", "2").await;
    let r = sales::reserve(&db, cmd("reserve"), order, req(line, 2, "2"))
        .await
        .unwrap();
    let (a, b) = (pick(&r, 0), pick(&r, 1));
    let doc = shipment_doc(&db, "shipment", &[a, b]).await;
    let picks = vec![
        json!({"reservation_id":a,"lot_id":u(10),"actual_qty":"1"}),
        json!({"reservation_id":b,"lot_id":u(11),"actual_qty":"1"}),
    ];
    let mut wrong = picks.clone();
    wrong[0]["lot_id"] = json!(u(11));
    assert!(matches!(
        ship(&db, "post", doc, &wrong).await,
        Err(Error::ReservationMismatch)
    ));
    sqlx::query("UPDATE lot SET recall_status='blocked' WHERE id=$1")
        .bind(u(11))
        .execute(&db)
        .await?;
    assert!(
        matches!(ship(&db,"post",doc,&picks).await,Err(Error::LotRecalled(_,lot)) if lot==u(11))
    );
    sqlx::query("UPDATE lot SET recall_status='clear' WHERE id=$1")
        .bind(u(11))
        .execute(&db)
        .await?;
    sqlx::query("UPDATE sku SET min_ship_days=12")
        .execute(&db)
        .await?;
    assert!(matches!(
        ship(&db, "post", doc, &picks).await,
        Err(Error::LotExpired(..))
    ));
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT sum(on_hand)::bigint,sum(reserved)::bigint,(SELECT count(*) FROM stock_entry) FROM stock_balance").fetch_one(&db).await?;
    assert_eq!(counts, (2, 2, 0));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn weighed_pick_can_add_only_unreserved_order_and_bucket_quantity(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    sqlx::query("UPDATE sku SET qty_scale=3")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO sku_unit(org_id,sku_id,unit_code,measure_mode) VALUES($1,$2,'变重箱','weighed')").bind(u(1)).bind(u(6)).execute(&db).await?;
    bucket(&db, 10, "quantity", 5, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "sale", "4").await;
    let r = pick(
        &sales::reserve(&db, cmd("r"), order, req(line, 2, "2"))
            .await
            .unwrap(),
        0,
    );
    let doc = shipment_doc(&db, "ship", &[r]).await;
    assert!(matches!(
        ship(
            &db,
            "post",
            doc,
            &[json!({"reservation_id":r,"actual_qty":"4.001"})]
        )
        .await,
        Err(Error::Insufficient)
    ));
    ship(
        &db,
        "post",
        doc,
        &[json!({"reservation_id":r,"actual_qty":"2.125"})],
    )
    .await
    .unwrap();
    let q:(String,String,String)=sqlx::query_as("SELECT b.on_hand::text,r.shipped::text,(SELECT quantity::text FROM reservation_event WHERE reason='shipment_weight_adjustment')
        FROM reservation r JOIN stock_balance b ON b.id=r.bucket_id").fetch_one(&db).await?;
    assert_eq!(q, ("2.875000".into(), "2.125000".into(), "0.125000".into()));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn serial_shipping_rescans_and_rechecks_expiry_before_worker(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "serial", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "0001", 1, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "sale", "1").await;
    let rid = pick(
        &sales::reserve(&db, cmd("reserve"), order, req(line, 2, "1"))
            .await
            .unwrap(),
        0,
    );
    let duplicate = json!({"reservation_id":rid,"warehouse_id":u(4),"sku_id":u(6),"base_qty":"1","serial_no":"0001"});
    let input =
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":[duplicate,duplicate]}))
            .unwrap();
    assert!(matches!(
        shipment::create(&db, cmd("duplicate"), input).await,
        Err(Error::SerialConflict)
    ));
    let doc = shipment_doc(&db, "shipment", &[rid]).await;
    let picks = |sn: &str| vec![json!({"reservation_id":rid,"serial_no":sn,"actual_qty":"1"})];
    assert!(matches!(
        ship(&db, "scan", doc, &picks("1")).await,
        Err(Error::ReservationMismatch)
    ));
    sqlx::query("UPDATE reservation SET expires_at=now() WHERE id=$1")
        .bind(rid)
        .execute(&db)
        .await?;
    assert!(matches!(
        ship(&db, "scan", doc, &picks("0001")).await,
        Err(Error::ReservationMismatch)
    ));
    assert!(sales::expire_next(&db).await?);
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT on_hand::bigint,reserved::bigint,(SELECT count(*) FROM posting) FROM stock_balance",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(counts, (1, 0, 0));
    let r = pick(
        &sales::reserve(&db, cmd("replacement"), order, req(line, 4, "1"))
            .await
            .unwrap(),
        0,
    );
    let d = shipment_doc(&db, "new", &[r]).await;
    let actual = vec![json!({"reservation_id":r,"serial_no":"0001","actual_qty":"1"})];
    let (first, second) = tokio::join!(ship(&db, "one", d, &actual), ship(&db, "two", d, &actual));
    assert!(matches!(
        (first, second),
        (Ok(_), Err(Error::Version)) | (Err(Error::Version), Ok(_))
    ));
    let tamper = sqlx::query("UPDATE trade_line SET amount_minor=amount_minor+1")
        .execute(&db)
        .await
        .unwrap_err();
    assert_eq!(
        tamper.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    let insert=sqlx::query("INSERT INTO reservation_event(org_id,id,reservation_id,kind,quantity,posting_id,actor_ref,occurred_at)
        SELECT org_id,$1,reservation_id,'ship',quantity,posting_id,actor_ref,occurred_at FROM reservation_event WHERE kind='ship'")
        .bind(u(60)).execute(&db).await.unwrap_err();
    assert_eq!(
        insert.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn returned_packs_reconcile_original_qty_cost_and_price(db: PgPool) -> sqlx::Result<()> {
    use psi_application::returns::{self, Kind};
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    sqlx::query("UPDATE sku SET qty_scale=2")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO sku_unit SELECT org_id,id,'包','fixed',0.666667 FROM sku")
        .execute(&db)
        .await?;
    bucket(&db, 10, "quantity", 2, None, "2026-01-01").await?;
    sqlx::query("UPDATE stock_balance SET value=101")
        .execute(&db)
        .await?;
    let mut order = draft("2.00");
    order.lines[0].order.unit_code = "包".into();
    order.lines[0].order.unit_qty = "3".into();
    let result = sales::create(&db, cmd("o"), order).await.unwrap();
    let order = serde_json::from_value(result["id"].clone()).unwrap();
    sales::confirm(&db, cmd("c"), order, 1).await.unwrap();
    let source = sqlx::query_scalar("SELECT id FROM sales_order_line")
        .fetch_one(&db)
        .await?;
    let reservation = pick(
        &sales::reserve(&db, cmd("r"), order, req(source, 2, "2"))
            .await
            .unwrap(),
        0,
    );
    let body = json!({"business_date":"2026-11-27","lines":[{"reservation_id":reservation,"sku_id":u(6),"warehouse_id":u(4),"base_qty":"2.00","unit_code":"包","unit_qty":"3"}]});
    let doc = shipment::create(&db, cmd("s"), serde_json::from_value(body).unwrap())
        .await
        .unwrap();
    let doc = serde_json::from_value(doc["id"].clone()).unwrap();
    ship(
        &db,
        "sp",
        doc,
        &[json!({"reservation_id":reservation,"actual_qty":"2.00","unit_qty":"3"})],
    )
    .await
    .unwrap();
    let orig: Uuid = sqlx::query_scalar("SELECT doc_line_id FROM trade_line")
        .fetch_one(&db)
        .await?;
    let line = json!({"original_line_id":orig,"warehouse_id":u(4),"sku_id":u(6),"unit_code":"包","unit_qty":"1"});
    let body = |count| {
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":vec![&line;count]}))
            .unwrap()
    };
    let mut docs = Vec::new();
    for (key, count) in [("one", 1), ("two", 2), ("race", 2)] {
        let d = returns::create(&db, cmd(key), Kind::Sales, body(count))
            .await
            .unwrap();
        docs.push(serde_json::from_value(d["id"].clone()).unwrap());
    }
    sqlx::query("UPDATE warehouse SET enabled=false WHERE id=$1")
        .bind(u(4))
        .execute(&db)
        .await?;
    assert!(matches!(
        returns::post(&db, cmd("one"), Kind::Sales, docs[0], 1).await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE warehouse SET enabled=true WHERE id=$1")
        .bind(u(4))
        .execute(&db)
        .await?;
    let first = returns::post(&db, cmd("one"), Kind::Sales, docs[0], 1)
        .await
        .unwrap();
    assert_eq!(
        first,
        returns::post(&db, cmd("one"), Kind::Sales, docs[0], 1)
            .await
            .unwrap()
    );
    let (a, b) = tokio::join!(
        returns::post(&db, cmd("two"), Kind::Sales, docs[1], 1),
        returns::post(&db, cmd("race"), Kind::Sales, docs[2], 1)
    );
    assert!(
        matches!(
            (&a, &b),
            (Ok(_), Err(Error::ReturnExceeded)) | (Err(Error::ReturnExceeded), Ok(_))
        ),
        "{a:?} {b:?}"
    );
    let rows:Vec<(String,i64,i64)>=sqlx::query_as("SELECT t.base_qty::text,t.amount_minor,t.cost_minor FROM trade_line t JOIN stock_doc_line l ON l.id=t.doc_line_id
        JOIN posting p ON p.id=t.posting_id WHERE t.original_line_id=$1 ORDER BY p.posted_at,l.line_no").bind(orig).fetch_all(&db).await?;
    assert_eq!(
        rows,
        [
            ("0.670000".into(), 157, 34),
            ("0.660000".into(), 155, 33),
            ("0.670000".into(), 157, 34)
        ]
    );
    let stock:(i64,i64,i64)=sqlx::query_as("SELECT on_hand::bigint,value,(SELECT shipped::bigint FROM sales_order_line) FROM stock_balance WHERE quality='pending'").fetch_one(&db).await?;
    assert_eq!(stock, (2, 101, 2));
    assert!(matches!(
        returns::create(&db, cmd("over"), Kind::Sales, body(1)).await,
        Err(Error::ReturnExceeded)
    ));
    let payload: Value = sqlx::query_scalar("SELECT payload FROM outbox WHERE aggregate_id=$1")
        .bind(serde_json::from_value::<Uuid>(first["posting_id"].clone()).unwrap())
        .fetch_one(&db)
        .await?;
    assert_eq!(payload["lines"][0]["original_line_id"], json!(orig));
    let lease = Uuid::now_v7();
    let claim = include_str!("../../../jobs/src/claim_outbox.sql");
    let original_event: Uuid = sqlx::query_scalar(claim).bind(lease).fetch_one(&db).await?;
    sqlx::query("UPDATE outbox SET delivered_at=now() WHERE event_id=$1")
        .bind(original_event)
        .execute(&db)
        .await?;
    assert!(
        sqlx::query(claim)
            .bind(lease)
            .fetch_optional(&db)
            .await?
            .is_none()
    );
    sqlx::query("UPDATE trade_line SET finance_entry_id=$1 WHERE doc_line_id=$2")
        .bind(Uuid::now_v7())
        .bind(orig)
        .execute(&db)
        .await?;
    assert!(
        sqlx::query(claim)
            .bind(lease)
            .fetch_optional(&db)
            .await?
            .is_some()
    );
    sqlx::query("DELETE FROM warehouse_grant")
        .execute(&db)
        .await?;
    assert!(matches!(
        returns::post(&db, cmd("one"), Kind::Sales, docs[0], 1).await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn serial_return_checks_original_identity_and_quarantines_recalled_goods(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::returns::{self, Kind};
    setup(&db, "serial", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "0007", 1, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "sale", "1").await;
    let reservation = pick(
        &sales::reserve(&db, cmd("reserve"), order, req(line, 2, "1"))
            .await
            .unwrap(),
        0,
    );
    let doc = shipment_doc(&db, "ship", &[reservation]).await;
    ship(
        &db,
        "post",
        doc,
        &[json!({"reservation_id":reservation,"actual_qty":"1","serial_no":"0007"})],
    )
    .await
    .unwrap();
    let original: Uuid = sqlx::query_scalar("SELECT doc_line_id FROM trade_line")
        .fetch_one(&db)
        .await?;
    let body = |sn| {
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":[{"warehouse_id":u(4),"sku_id":u(6),"serial_no":sn,"original_line_id":original,"base_qty":"1"}]})).unwrap()
    };
    assert!(matches!(
        returns::create(&db, cmd("ret"), Kind::Sales, body("7")).await,
        Err(Error::Invalid)
    ));
    let saved = returns::create(&db, cmd("ret"), Kind::Sales, body("0007"))
        .await
        .unwrap();
    sqlx::query("UPDATE lot SET recall_status='blocked'")
        .execute(&db)
        .await?;
    returns::post(
        &db,
        cmd("post"),
        Kind::Sales,
        serde_json::from_value(saved["id"].clone()).unwrap(),
        1,
    )
    .await
    .unwrap();
    let quality: String = sqlx::query_scalar("SELECT quality FROM stock_balance WHERE on_hand>0")
        .fetch_one(&db)
        .await?;
    assert_eq!(quality, "quarantined");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn custody_registration_and_claim_are_atomic_across_warehouses(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::returns::custody;
    setup(&db, "serial", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "007", 1, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "sale", "1").await;
    let r = pick(
        &sales::reserve(&db, cmd("reserve"), order, req(line, 2, "1"))
            .await
            .unwrap(),
        0,
    );
    let shipped = shipment_doc(&db, "ship", &[r]).await;
    ship(
        &db,
        "post",
        shipped,
        &[json!({"reservation_id":r,"actual_qty":"1","serial_no":"007"})],
    )
    .await
    .unwrap();
    let orig: Uuid = sqlx::query_scalar("SELECT doc_line_id FROM trade_line")
        .fetch_one(&db)
        .await?;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,'HOLD','保管仓','Asia/Shanghai','quarantine')")
        .bind(u(1)).bind(u(40)).execute(&db).await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(2))
        .bind(u(40))
        .execute(&db)
        .await?;
    let registration = |label, desc| {
        serde_json::from_value(json!({"warehouse_id":u(40),"custody_tag":label,"description":desc,"quantity":"1","unit_code":"件","evidence_ref":"photo/007"})).unwrap()
    };
    let (a, b) = tokio::join!(
        custody::register(&db, cmd("a"), registration("t", "待查设备")),
        custody::register(&db, cmd("b"), registration("t", "待查设备"))
    );
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert!(matches!(
        custody::register(&db, cmd("c"), registration("t", "另一设备")).await,
        Err(Error::Conflict)
    ));
    let id = serde_json::from_value(first["id"].clone()).unwrap();
    let claim = |sn| {
        serde_json::from_value(
            json!({"original_line_id":orig,"expected_version":1,"serial_no":sn,"base_qty":"1"}),
        )
        .unwrap()
    };
    assert!(matches!(
        custody::claim(&db, cmd("try"), id, claim("7")).await,
        Err(Error::Invalid)
    ));
    let before:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM unidentified_return),(SELECT count(*) FROM stock_doc),(SELECT count(*) FROM outbox),
        (SELECT sum(on_hand)::bigint FROM stock_balance)").fetch_one(&db).await?;
    assert_eq!(before, (1, 1, 1, 0));
    let (a, b) = tokio::join!(
        custody::claim(&db, cmd("x"), id, claim("007")),
        custody::claim(&db, cmd("y"), id, claim("007"))
    );
    let (key, claimed) = match (a, b) {
        (Ok(v), Err(Error::State)) => ("x", v),
        (Err(Error::State), Ok(v)) => ("y", v),
        pair => panic!("unexpected claim results {pair:?}"),
    };
    assert_eq!(
        claimed,
        custody::claim(&db, cmd(key), id, claim("007"))
            .await
            .unwrap()
    );
    let read_sql = include_str!("../../../http/sql/custody_detail.sql");
    let full: Value = sqlx::query_scalar(read_sql)
        .bind(u(1))
        .bind(u(2))
        .bind(id)
        .fetch_one(&db)
        .await?;
    assert_eq!(full["original_line_id"], json!(orig));
    assert_eq!(full["posting_id"], claimed["posting_id"]);
    let stock: (Uuid, String, i64) = sqlx::query_as(
        "SELECT warehouse_id,quality,on_hand::bigint FROM stock_balance WHERE on_hand>0",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(stock, (u(4), "pending".into(), 1));
    assert!(
        sqlx::query("UPDATE unidentified_return SET description='edited' WHERE id=$1")
            .bind(id)
            .execute(&db)
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM warehouse_grant WHERE warehouse_id=$1")
        .bind(u(4))
        .execute(&db)
        .await?;
    assert!(matches!(
        custody::claim(&db, cmd(key), id, claim("007")).await,
        Err(Error::Hidden)
    ));
    let partial: Value = sqlx::query_scalar(read_sql)
        .bind(u(1))
        .bind(u(2))
        .bind(id)
        .fetch_one(&db)
        .await?;
    assert_eq!(partial["status"], "claimed");
    assert!(partial.get("original_line_id").is_none() && partial.get("posting_id").is_none());
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn custody_claim_requires_the_whole_parcel_before_inspection_can_release_it(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::{
        inspection::{self, Action},
        returns::custody,
    };
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_inspector' FROM member")
        .execute(&db)
        .await?;
    bucket(&db, 10, "quantity", 3, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "sale", "3").await;
    let r = pick(
        &sales::reserve(&db, cmd("reserve"), order, req(line, 2, "3"))
            .await
            .unwrap(),
        0,
    );
    let doc = shipment_doc(&db, "ship", &[r]).await;
    ship(
        &db,
        "ship-post",
        doc,
        &[json!({"reservation_id":r,"actual_qty":"3"})],
    )
    .await
    .unwrap();
    let original: Uuid = sqlx::query_scalar("SELECT doc_line_id FROM trade_line")
        .fetch_one(&db)
        .await?;
    let reg=serde_json::from_value(json!({"warehouse_id":u(4),"custody_tag":"两件一包","description":"标签待查","quantity":"2","unit_code":"件","evidence_ref":"custody/photo"})).unwrap();
    let registered = custody::register(&db, cmd("reg"), reg).await.unwrap();
    let id = serde_json::from_value(registered["id"].clone()).unwrap();
    let body = |qty| {
        serde_json::from_value(
            json!({"expected_version":1,"original_line_id":original,"base_qty":qty}),
        )
        .unwrap()
    };
    assert!(matches!(
        custody::claim(&db, cmd("claim"), id, body("1")).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM return_source")
            .fetch_one(&db)
            .await?,
        0
    );
    let claimed = custody::claim(&db, cmd("claim"), id, body("2"))
        .await
        .unwrap();
    let inspect=serde_json::from_value(json!({"source_stock_line_id":claimed["claimed_line_id"],"inspected_at":"2020-01-01T00:00:00Z","result":"合格",
        "qualified_qty":"2","quarantined_qty":"0"})).unwrap();
    let check = inspection::create(&db, cmd("qc"), inspect).await.unwrap();
    inspection::transition(
        &db,
        cmd("qc-post"),
        serde_json::from_value(check["id"].clone()).unwrap(),
        1,
        Action::Post,
    )
    .await
    .unwrap();
    let totals:(i64,i64,i64)=sqlx::query_as("SELECT on_hand::bigint,value,(SELECT count(*) FROM outbox) FROM stock_balance WHERE quality='qualified'").fetch_one(&db).await?;
    assert_eq!(totals, (2, 2, 2));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn order_closure_releases_only_unshipped_holds_and_reopens_explicit_quantity(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::order::{self, Action, Kind};
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "quantity", 5, None, "2026-01-01").await?;
    let (doc, line) = confirmed(&db, "order", "5").await;
    let r = pick(
        &sales::reserve(&db, cmd("reserve"), doc, req(line, 2, "5"))
            .await
            .unwrap(),
        0,
    );
    let sd = shipment_doc(&db, "ship", &[r]).await;
    ship(
        &db,
        "post",
        sd,
        &[json!({"reservation_id":r,"actual_qty":"2"})],
    )
    .await
    .unwrap();
    let body = |version, amount| order::Change {
        expected_version: version,
        reason: "客户调整数量".into(),
        line_ids: Some(vec![line]),
        quantity: amount,
    };
    let cancel = order::Change {
        expected_version: 4,
        reason: "取消订单".into(),
        line_ids: None,
        quantity: None,
    };
    assert!(matches!(
        order::change(&db, cmd("cancel"), Kind::Sales, doc, Action::Cancel, cancel).await,
        Err(Error::State)
    ));
    let (a, b) = tokio::join!(
        order::change(
            &db,
            cmd("close"),
            Kind::Sales,
            doc,
            Action::CloseRemainder,
            body(4, None)
        ),
        order::change(
            &db,
            cmd("close"),
            Kind::Sales,
            doc,
            Action::CloseRemainder,
            body(4, None)
        )
    );
    let closed = a.unwrap();
    assert_eq!(closed, b.unwrap());
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["lines"][0]["quantity"], "3.000000");
    assert_eq!(closed["released_reservation_ids"], json!([r]));
    let state:(i64,i64,String,i64,i64)=sqlx::query_as("SELECT b.on_hand::bigint,b.reserved::bigint,r.state,r.shipped::bigint,r.released::bigint FROM stock_balance b,reservation r").fetch_one(&db).await?;
    assert_eq!(state, (3, 0, "released".into(), 2, 3));
    assert!(matches!(
        order::change(
            &db,
            cmd("reopen"),
            Kind::Sales,
            doc,
            Action::Reopen,
            body(5, Some("2".into()))
        )
        .await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_supervisor' FROM member")
        .execute(&db)
        .await?;
    assert!(matches!(
        order::change(
            &db,
            cmd("reopen"),
            Kind::Sales,
            doc,
            Action::Reopen,
            body(5, Some("4".into()))
        )
        .await,
        Err(Error::State)
    ));
    let reopened = order::change(
        &db,
        cmd("reopen"),
        Kind::Sales,
        doc,
        Action::Reopen,
        body(5, Some("2".into())),
    )
    .await
    .unwrap();
    assert_eq!(reopened["status"], "confirmed");
    assert_eq!(reopened["lines"][0]["closed"], "1.000000");
    let facts:(i64,i64,i64,i64)=sqlx::query_as("SELECT l.shipped::bigint,l.closed::bigint,b.reserved::bigint,
        (SELECT count(*) FROM reservation_event WHERE kind='release') FROM sales_order_line l,stock_balance b").fetch_one(&db).await?;
    assert_eq!(facts, (2, 1, 0, 1));
    assert!(matches!(
        sales::reserve(&db, cmd("new"), doc, req(line, 6, "3")).await,
        Err(Error::Insufficient)
    ));
    sales::reserve(&db, cmd("new"), doc, req(line, 6, "2"))
        .await
        .unwrap();
    Ok(())
}
#[sqlx::test(migrations = "../../migrations")]
async fn cancelled_order_releases_the_last_reservation_and_cannot_reopen(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::order::{self, Action, Kind};
    setup(&db, "quantity", false).await?;
    warehouse_role(&db).await?;
    bucket(&db, 10, "quantity", 1, None, "2026-01-01").await?;
    let (doc, line) = confirmed(&db, "order", "1").await;
    let r = pick(
        &sales::reserve(&db, cmd("alloc"), doc, req(line, 2, "1"))
            .await
            .unwrap(),
        0,
    );
    sqlx::query("UPDATE reservation SET state='pending_realloc'")
        .execute(&db)
        .await?;
    let body = |v| order::Change {
        expected_version: v,
        reason: "客户取消采购".into(),
        line_ids: None,
        quantity: None,
    };
    let cancelled = order::change(
        &db,
        cmd("cancel"),
        Kind::Sales,
        doc,
        Action::Cancel,
        body(3),
    )
    .await
    .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["released_reservation_ids"], json!([r]));
    assert_eq!(
        cancelled,
        order::change(
            &db,
            cmd("cancel"),
            Kind::Sales,
            doc,
            Action::Cancel,
            body(3)
        )
        .await
        .unwrap()
    );
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_supervisor' FROM member")
        .execute(&db)
        .await?;
    assert!(matches!(
        order::change(&db, cmd("open"), Kind::Sales, doc, Action::Reopen, body(4)).await,
        Err(Error::State)
    ));
    let (next, nline) = confirmed(&db, "replacement", "1").await;
    sales::reserve(&db, cmd("reassign"), next, req(nline, 2, "1"))
        .await
        .unwrap();
    let audit:Value=sqlx::query_scalar("SELECT after_summary FROM audit_event WHERE action='order.cancel' AND resource_type='sales_order' AND resource_id=$1").bind(doc).fetch_one(&db).await?;
    assert_eq!(audit["reason"], "客户取消采购");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_customer_destruction_and_sales_return_share_one_limit(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::{recall, returns};
    setup(&db, "lot", false).await?;
    warehouse_role(&db).await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_supervisor' FROM member")
        .execute(&db)
        .await?;
    bucket(&db, 10, "LOT-A", 10, None, "2026-01-01").await?;
    let (order, line) = confirmed(&db, "order", "10").await;
    let reserve = sales::reserve(&db, cmd("allocate"), order, req(line, 2, "10"))
        .await
        .unwrap();
    let rid = pick(&reserve, 0);
    let doc = shipment_doc(&db, "ship", &[rid]).await;
    ship(
        &db,
        "post",
        doc,
        &[json!({"reservation_id":rid,"lot_id":u(10),"actual_qty":"10"})],
    )
    .await
    .unwrap();
    let original: Uuid = sqlx::query_scalar("SELECT doc_line_id FROM shipment_source")
        .fetch_one(&db)
        .await?;
    let draft = recall::create(
        &db,
        cmd("case"),
        recall::Create {
            lot_ids: vec![u(10)],
            reason: "质控核查".into(),
        },
    )
    .await
    .unwrap();
    let case = serde_json::from_value(draft["id"].clone()).unwrap();
    recall::activate(&db, cmd("activate"), case, 1)
        .await
        .unwrap();
    let body=serde_json::from_value(json!({"business_date":"2026-11-27","lines":[{
        "warehouse_id":u(4),"sku_id":u(6),"lot_id":u(10),"original_line_id":original,"base_qty":"8"}]})).unwrap();
    let saved = returns::create(&db, cmd("ret"), returns::Kind::Sales, body)
        .await
        .unwrap();
    let ret = serde_json::from_value(saved["id"].clone()).unwrap();
    let proof=serde_json::from_value(json!({"shipment_line_id":original,"customer_id":u(5),"lot_id":u(10),
        "kind":"destroyed","quantity":"3","evidence_ref":"photo:destroy","evidence_line_key":"row-1"})).unwrap();
    let (returned, destroyed) = tokio::join!(
        returns::post(&db, cmd("return-post"), returns::Kind::Sales, ret, 1),
        recall::dispose(&db, cmd("destroy"), case, proof)
    );
    assert!(
        matches!(
            (&returned, &destroyed),
            (Ok(_), Err(Error::ReturnExceeded)) | (Err(Error::ReturnExceeded), Ok(_))
        ),
        "{returned:?} {destroyed:?}"
    );
    let (returned_qty,destroyed_qty):(i64,i64)=sqlx::query_as("SELECT
        coalesce((SELECT sum(base_qty) FROM trade_line WHERE original_line_id=$1),0)::bigint,
        coalesce((SELECT sum(quantity) FROM recall_disposition WHERE shipment_line_id=$1),0)::bigint")
        .bind(original).fetch_one(&db).await?;
    assert!(matches!((returned_qty, destroyed_qty), (8, 0) | (0, 3)));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn recall_rechecks_lot_scope_and_serializes_with_cross_lot_shipment(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::recall;
    setup(&db, "lot", false).await?;
    warehouse_role(&db).await?;
    for n in [10, 11] {
        bucket(&db, n, &format!("A-{n}"), 1, None, "2026-01-01").await?;
    }
    let (order, line) = confirmed(&db, "order", "2").await;
    let reserved = sales::reserve(&db, cmd("reserve"), order, req(line, 2, "2"))
        .await
        .unwrap();
    let ids = [pick(&reserved, 0), pick(&reserved, 1)];
    let doc = shipment_doc(&db, "doc", &ids).await;
    let input = || recall::Create {
        lot_ids: vec![u(11), u(10)],
        reason: "供应商确认".into(),
    };
    assert!(matches!(
        recall::create(&db, cmd("case"), input()).await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_supervisor' FROM member")
        .execute(&db)
        .await?;
    let draft = recall::create(&db, cmd("case"), input()).await.unwrap();
    let case = serde_json::from_value(draft["id"].clone()).unwrap();
    let picks = [
        json!({"reservation_id":ids[0],"lot_id":u(10),"actual_qty":"1"}),
        json!({"reservation_id":ids[1],"lot_id":u(11),"actual_qty":"1"}),
    ];
    let (activated, shipped) = tokio::join!(
        recall::activate(&db, cmd("activate"), case, 1),
        ship(&db, "post", doc, &picks)
    );
    let activated = activated.unwrap();
    assert_eq!(
        activated,
        recall::activate(&db, cmd("activate"), case, 1)
            .await
            .unwrap()
    );
    let result:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM lot WHERE recall_status='blocked'),
        (SELECT count(*) FROM stock_entry),(SELECT count(*) FROM reservation WHERE state='pending_realloc'),
        (SELECT count(*) FROM reservation_event WHERE kind='recall')").fetch_one(&db).await?;
    match shipped {
        Ok(_) => assert_eq!(result, (2, 2, 0, 0)),
        Err(Error::LotRecalled(..)) => assert_eq!(result, (2, 0, 2, 2)),
        other => panic!("{other:?}"),
    };
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(2))
        .execute(&db)
        .await?;
    assert!(matches!(
        recall::activate(&db, cmd("activate"), case, 1).await,
        Err(Error::Hidden)
    ));
    assert!(matches!(
        recall::create(&db, cmd("case"), input()).await,
        Err(Error::Hidden)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn overlapping_review_approvals_keep_reservations_pending_and_recheck_scope(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::{command::Command, recall};
    setup(&db, "lot", false).await?;
    bucket(&db, 10, "A", 5, None, "2026-01-01").await?;
    sqlx::query(
        "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,'https://issuer.test',$3)",
    )
    .bind(u(1))
    .bind(u(40))
    .bind(u(41).to_string())
    .execute(&db)
    .await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'quality_supervisor' FROM member")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(40))
        .bind(u(4))
        .execute(&db)
        .await?;
    let (order, line) = confirmed(&db, "so", "2").await;
    sales::reserve(&db, cmd("res"), order, req(line, 2, "2"))
        .await
        .unwrap();
    let mut requests = Vec::new();
    for key in ["A", "B"] {
        let doc = recall::create(
            &db,
            cmd(key),
            recall::Create {
                reason: key.into(),
                lot_ids: vec![u(10)],
            },
        )
        .await
        .unwrap();
        let case = serde_json::from_value(doc["id"].clone()).unwrap();
        recall::activate(&db, cmd(key), case, 1).await.unwrap();
        let request=serde_json::from_value(json!({"kind":"release","lot_id":u(10),"expected_version":2,"evidence_ref":"test:lab","reason":"检验完成"})).unwrap();
        let r = recall::request_review(&db, cmd(key), case, request)
            .await
            .unwrap();
        requests.push((
            case,
            serde_json::from_value(r["review_id"].clone()).unwrap(),
        ));
    }
    let approve =
        || serde_json::from_value(json!({"expected_version":3,"decision":"approve"})).unwrap();
    let (a, ra) = requests[0];
    let (b, rb) = requests[1];
    assert!(matches!(
        recall::decide(&db, cmd("self"), a, ra, approve()).await,
        Err(Error::Denied)
    ));
    let peer = |key| Command {
        subject: u(41),
        ..cmd(key)
    };
    let (x, y) = tokio::join!(
        recall::decide(&db, peer("approve-A"), a, ra, approve()),
        recall::decide(&db, peer("approve-B"), b, rb, approve())
    );
    assert!(x.is_ok() && y.is_ok(), "{x:?} / {y:?}");
    let result:(String,String,i64,i64)=sqlx::query_as("SELECT l.recall_status,r.state,b.reserved::bigint,
        (SELECT count(*) FROM recall_lot WHERE released_by=$1) FROM reservation r JOIN lot l ON l.id=r.lot_id JOIN stock_balance b ON b.id=r.bucket_id")
        .bind(u(40)).fetch_one(&db).await?;
    assert_eq!(result, ("clear".into(), "pending_realloc".into(), 2, 2));
    assert!(
        sqlx::query("UPDATE recall_review SET reason='changed' WHERE id=$1")
            .bind(ra)
            .execute(&db)
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(40))
        .execute(&db)
        .await?;
    assert!(matches!(
        recall::decide(&db, peer("approve-A"), a, ra, approve()).await,
        Err(Error::Hidden)
    ));
    Ok(())
}
