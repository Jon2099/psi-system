use psi_application::{
    command::{Command, Error},
    opening::{self, Action, Create, read::View},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn command(subject: u128, key: &str) -> Command<'_> {
    Command {
        org: id(1),
        subject: id(subject),
        issuer: "https://issuer.test",
        key,
        request_id: "opening-test",
        correlation_id: None,
    }
}

async fn setup(db: &PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await?;
    sqlx::query(
        "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,'https://issuer.test',$3)",
    )
    .bind(id(1))
    .bind(id(8))
    .bind(id(9).to_string())
    .execute(db)
    .await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(id(1))
        .bind(id(8))
        .bind(id(4))
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO member_capability SELECT $1,$2,unnest($3::text[])")
        .bind(id(1))
        .bind(id(2))
        .bind(vec![
            "opening.import",
            "opening.read",
            "opening.post",
            "opening.approve",
        ])
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO member_capability VALUES($1,$2,'opening.approve')")
        .bind(id(1))
        .bind(id(8))
        .execute(db)
        .await?;
    Ok(())
}

fn row(quality: &str, qty: &str, value: &str) -> Value {
    json!({"warehouse_id": id(4).simple().to_string(), "sku_id":id(6),"unit_code":"件","unit_qty":qty,
        "base_qty":qty,"quality":quality,"supplier_id":id(5),"input_value_minor":value})
}
fn source(total: &str, rows: Vec<Value>) -> Create {
    serde_json::from_value(json!({"business_date":"2026-11-27","source_ref":"stocktake/november","total_minor":total,"rows":rows})).unwrap()
}
fn batch(v: &Value) -> Uuid {
    serde_json::from_value(v["import_id"].clone()).unwrap()
}
async fn counts(db: &PgPool) -> sqlx::Result<(i64, i64, i64, i64, i64)> {
    sqlx::query_as("SELECT (SELECT count(*) FROM lot),(SELECT count(*) FROM stock_balance),(SELECT count(*) FROM stock_entry),
        (SELECT count(*) FROM posting),(SELECT count(*) FROM report_dirty)").fetch_one(db).await
}

#[tokio::test]
async fn rejects_oversized_opening_before_acquiring_a_connection() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    pool.close().await;
    let rows = vec![row("qualified", "1", "10"); 2001];
    assert!(matches!(
        opening::create(&pool, command(3, "oversize"), source("20010", rows)).await,
        Err(Error::Invalid)
    ));
}

#[sqlx::test(migrations = "../../migrations")]
async fn validation_keeps_evidence_without_inventory(db: PgPool) -> sqlx::Result<()> {
    setup(&db).await?;
    let rows = vec![row("qualified", "1.1", "40"), row("pending", "2", "0")];
    let created = opening::create(&db, command(3, "create"), source("40", rows))
        .await
        .unwrap();
    let key = batch(&created);
    let failed = opening::transition(&db, command(3, "validate"), key, 1, Action::Validate)
        .await
        .unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(
        failed["errors"][0]["error_code"],
        "INVALID_QUANTITY_OR_CONVERSION"
    );
    assert_eq!(
        failed["errors"][1]["error_code"],
        "ZERO_VALUE_REASON_REQUIRED"
    );
    let mut conn = db.acquire().await?;
    let v = View::load(&mut conn, id(1), key, "https://issuer.test", id(3))
        .await
        .unwrap();
    assert_eq!(v.detail["error_rows"], 2);
    let stored = v.rows(&mut conn, None, 5).await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1].1["error_code"], "ZERO_VALUE_REASON_REQUIRED");
    assert!(stored[0].1["payload"].get("input_value_minor").is_none());
    drop(conn);
    let bad_total = opening::create(
        &db,
        command(3, "mismatch"),
        source("50", vec![row("qualified", "1", "49")]),
    )
    .await
    .unwrap();
    let key = batch(&bad_total);
    let failed = opening::transition(&db, command(3, "validate-total"), key, 1, Action::Validate)
        .await
        .unwrap();
    assert_eq!(failed["error_code"], "SOURCE_TOTAL_MISMATCH");
    let mut conn = db.acquire().await?;
    let v = View::load(&mut conn, id(1), key, "https://issuer.test", id(3))
        .await
        .unwrap();
    assert_eq!(v.detail["error_code"], "SOURCE_TOTAL_MISMATCH");
    assert_eq!(counts(&db).await?, (0, 0, 0, 0, 0));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn authorized_batch_posts_once_and_recovers_from_partial_failure(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db).await?;
    let rows = vec![row("qualified", "2", "41"), row("pending", "1", "10")];
    let created = opening::create(&db, command(3, "draft"), source("51", rows.clone()))
        .await
        .unwrap();
    let key = batch(&created);
    assert_eq!(
        opening::create(&db, command(3, "draft"), source("51", rows.clone()))
            .await
            .unwrap(),
        created
    );
    let mut duplicate = source("51", rows);
    duplicate.source_ref = "stocktake/copy".into();
    assert!(matches!(
        opening::create(&db, command(3, "duplicate"), duplicate).await,
        Err(Error::State)
    ));
    assert_eq!(
        opening::transition(&db, command(3, "validate"), key, 1, Action::Validate)
            .await
            .unwrap()["status"],
        "validated"
    );
    assert!(matches!(
        opening::transition(&db, command(3, "own"), key, 2, Action::Approve).await,
        Err(Error::Denied)
    ));
    assert_eq!(
        opening::transition(&db, command(9, "review"), key, 2, Action::Approve)
            .await
            .unwrap()["status"],
        "approved"
    );
    assert_eq!(counts(&db).await?, (0, 0, 0, 0, 0));
    sqlx::raw_sql("CREATE FUNCTION fail_second() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.quality='pending' THEN RAISE EXCEPTION 'test fault'; END IF; RETURN NEW; END $$;
        CREATE TRIGGER inject_failure BEFORE INSERT ON stock_entry FOR EACH ROW EXECUTE FUNCTION fail_second()").execute(&db).await?;
    assert!(matches!(
        opening::transition(&db, command(3, "post"), key, 3, Action::Post).await,
        Err(Error::Database(_))
    ));
    assert_eq!(counts(&db).await?, (0, 0, 0, 0, 0));
    let valid: i64 =
        sqlx::query_scalar("SELECT count(*) FROM opening_import_row WHERE status='valid'")
            .fetch_one(&db)
            .await?;
    assert_eq!(valid, 2);
    sqlx::query("DROP TRIGGER inject_failure ON stock_entry")
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(
        opening::transition(&db, command(3, "post"), key, 3, Action::Post),
        opening::transition(&db, command(3, "post"), key, 3, Action::Post)
    );
    let posted = a.unwrap();
    assert_eq!(b.unwrap(), posted);
    assert_eq!(posted["status"], "posted");
    assert_eq!(counts(&db).await?, (1, 2, 2, 1, 2));
    let facts:(i64,i64,i64)=sqlx::query_as("SELECT sum(on_hand)::bigint,sum(value)::bigint,(SELECT count(*) FROM outbox) FROM stock_balance").fetch_one(&db).await?;
    assert_eq!(facts, (3, 51, 0));
    let mut conn = db.acquire().await?;
    let v = View::load(&mut conn, id(1), key, "https://issuer.test", id(3))
        .await
        .unwrap();
    let stored = v.rows(&mut conn, None, 5).await.unwrap();
    for (i, (_, s)) in stored.iter().enumerate() {
        assert_eq!(s["status"], "posted");
        assert_eq!(s["target_id"], posted["rows"][i]["target_id"]);
    }
    drop(conn);
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(id(2))
        .execute(&db)
        .await?;
    assert!(matches!(
        opening::transition(&db, command(3, "post"), key, 3, Action::Post).await,
        Err(Error::Denied)
    ));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn only_one_approved_batch_can_set_the_opening_balance(db: PgPool) -> sqlx::Result<()> {
    setup(&db).await?;
    let mut batches = Vec::new();
    for amount in ["50", "51"] {
        let v = opening::create(
            &db,
            command(3, amount),
            source(amount, vec![row("qualified", "1", amount)]),
        )
        .await
        .unwrap();
        let key = batch(&v);
        opening::transition(&db, command(3, amount), key, 1, Action::Validate)
            .await
            .unwrap();
        opening::transition(&db, command(9, amount), key, 2, Action::Approve)
            .await
            .unwrap();
        batches.push(key);
    }
    let (a, b) = tokio::join!(
        opening::transition(&db, command(3, "post-a"), batches[0], 3, Action::Post),
        opening::transition(&db, command(3, "post-b"), batches[1], 3, Action::Post)
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(Error::State)) | (Err(Error::State), Ok(_))
    ));
    assert_eq!(counts(&db).await?, (1, 1, 1, 1, 1));
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn dated_lot_requires_evidence_and_rechecks_rules(db: PgPool) -> sqlx::Result<()> {
    setup(&db).await?;
    sqlx::query("UPDATE sku SET tracking_mode='lot',expiry_required=true")
        .execute(&db)
        .await?;
    let mut dated = row("qualified", "5", "45");
    dated["internal_no"] = json!("001");
    dated["produced_on"] = json!("2026-10-01");
    dated["expires_on"] = json!("2099-10-01");
    let v = opening::create(
        &db,
        command(3, "missing-evidence"),
        source("45", vec![dated.clone()]),
    )
    .await
    .unwrap();
    let failed = opening::transition(&db, command(3, "missing"), batch(&v), 1, Action::Validate)
        .await
        .unwrap();
    assert_eq!(failed["errors"][0]["error_code"], "DATE_EVIDENCE_REQUIRED");
    dated["evidence_ref"] = json!("labels/001");
    dated["date_source"] = json!("supplier_label");
    dated["date_rule_version"] = json!(1);
    let v = opening::create(&db, command(3, "with-evidence"), source("45", vec![dated]))
        .await
        .unwrap();
    let key = batch(&v);
    opening::transition(&db, command(3, "check"), key, 1, Action::Validate)
        .await
        .unwrap();
    opening::transition(&db, command(9, "review"), key, 2, Action::Approve)
        .await
        .unwrap();
    sqlx::query("UPDATE sku SET enabled=false")
        .execute(&db)
        .await?;
    assert!(matches!(
        opening::transition(&db, command(3, "post"), key, 3, Action::Post).await,
        Err(Error::State)
    ));
    assert_eq!(counts(&db).await?, (0, 0, 0, 0, 0));
    sqlx::query("UPDATE sku SET enabled=true")
        .execute(&db)
        .await?;
    opening::transition(&db, command(3, "post"), key, 3, Action::Post)
        .await
        .unwrap();
    let (reviewer, locked, source): (Uuid, bool, String) =
        sqlx::query_as("SELECT verified_by,date_locked_at>=verified_at,date_source FROM lot")
            .fetch_one(&db)
            .await?;
    assert_eq!(
        (reviewer, locked, source),
        (id(8), true, "supplier_label".into())
    );
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn opening_reversal_releases_the_batch_and_preserves_its_import_rows(
    db: PgPool,
) -> sqlx::Result<()> {
    use psi_application::reversal;
    setup(&db).await?;
    let data = || {
        source(
            "51",
            vec![row("qualified", "2", "41"), row("pending", "1", "10")],
        )
    };
    let book = |batch, key| opening::transition(&db, command(3, key), batch, 3, Action::Post);
    let original = batch(
        &opening::create(&db, command(3, "batch"), data())
            .await
            .unwrap(),
    );
    opening::transition(&db, command(3, "check"), original, 1, Action::Validate)
        .await
        .unwrap();
    opening::transition(&db, command(9, "approve"), original, 2, Action::Approve)
        .await
        .unwrap();
    let baseline = book(original, "book").await.unwrap();
    let draft = |version| {
        serde_json::from_value(
            json!({"original_posting_id":baseline["posting_id"],"expected_opening_version":version,
        "business_date":"2026-11-27","reason":"重新核对期初盘点单"}),
        )
        .unwrap()
    };
    assert!(matches!(
        reversal::create(&db, command(3, "stale"), draft(3)).await,
        Err(Error::Version)
    ));
    let rv = reversal::create(&db, command(3, "rv"), draft(4))
        .await
        .unwrap();
    let correction = serde_json::from_value(rv["id"].clone()).unwrap();
    let review = |expected_version| reversal::Decision {
        expected_version,
        reason: None,
    };
    assert!(matches!(
        reversal::act(
            &db,
            command(3, "self"),
            correction,
            reversal::Action::Approve,
            review(1)
        )
        .await,
        Err(Error::Denied)
    ));
    reversal::act(
        &db,
        command(3, "submit"),
        correction,
        reversal::Action::Submit,
        review(1),
    )
    .await
    .unwrap();
    let rejected = reversal::act(
        &db,
        command(9, "reject"),
        correction,
        reversal::Action::Reject,
        reversal::Decision {
            expected_version: 2,
            reason: Some("需要追溯源文件".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(rejected.1["status"], "draft");
    reversal::act(
        &db,
        command(3, "resubmit"),
        correction,
        reversal::Action::Submit,
        review(3),
    )
    .await
    .unwrap();
    reversal::act(
        &db,
        command(9, "independent"),
        correction,
        reversal::Action::Approve,
        review(4),
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO member_role VALUES($1,$2,'warehouse_operator')")
        .bind(id(1))
        .bind(id(8))
        .execute(&db)
        .await?;
    assert!(matches!(
        reversal::act(
            &db,
            command(9, "use-stock-role"),
            correction,
            reversal::Action::Post,
            review(5)
        )
        .await,
        Err(Error::Denied)
    ));
    let (_, done) = reversal::act(
        &db,
        command(3, "correct"),
        correction,
        reversal::Action::Post,
        review(5),
    )
    .await
    .unwrap();
    let result = reversal::act(
        &db,
        command(3, "correct"),
        correction,
        reversal::Action::Post,
        review(5),
    )
    .await
    .unwrap();
    assert_eq!(result.1, done);
    let mut tx = db.begin().await?;
    let closed = View::load(&mut tx, id(1), original, "https://issuer.test", id(3))
        .await
        .unwrap();
    assert_eq!(closed.detail["status"], "reversed");
    assert_eq!(closed.detail["version"], 5);
    assert_eq!(closed.detail["reversal_ref"], done["posting_id"]);
    for (n, (_, row)) in closed
        .rows(&mut tx, None, 2)
        .await
        .unwrap()
        .iter()
        .enumerate()
    {
        assert_eq!(row["status"], "posted");
        assert_eq!(row["target_id"], baseline["rows"][n]["target_id"]);
    }
    tx.commit().await?;
    let qty_value = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT sum(on_hand)::bigint,sum(value)::bigint FROM stock_balance",
        )
        .fetch_one(&db)
    };
    assert_eq!(qty_value().await?, (0, 0));
    let fresh = batch(
        &opening::create(&db, command(3, "same-file"), data())
            .await
            .unwrap(),
    );
    assert_ne!(fresh, original);
    opening::transition(
        &db,
        command(3, "validate-reimport"),
        fresh,
        1,
        Action::Validate,
    )
    .await
    .unwrap();
    opening::transition(
        &db,
        command(9, "approve-reimport"),
        fresh,
        2,
        Action::Approve,
    )
    .await
    .unwrap();
    book(fresh, "restore-baseline").await.unwrap();
    assert_eq!(qty_value().await?, (3, 51));
    Ok(())
}
