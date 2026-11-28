use psi_application::{
    command::{Command, Error},
    loss::{self, Action, Decision},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn cmd(key: &str, supervisor: bool) -> Command<'_> {
    Command {
        org: u(1),
        issuer: "https://issuer.test",
        subject: if supervisor { u(9) } else { u(3) },
        key,
        request_id: "loss-test",
        correlation_id: None,
    }
}
async fn setup(db: &PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await?;
    sqlx::query(
        "INSERT INTO member(org_id,id,issuer,subject) SELECT org_id,$1,issuer,$2 FROM member",
    )
    .bind(u(8))
    .bind(u(9).to_string())
    .execute(db)
    .await?;
    sqlx::query("INSERT INTO member_role SELECT org_id,id,role FROM member CROSS JOIN (VALUES('warehouse_operator'),('warehouse_supervisor')) r(role)").execute(db).await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(8))
        .bind(u(4))
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO lot(org_id,id,sku_id,internal_no,tracking_mode,first_received_at,label_snapshot) VALUES($1,$2,$3,'quantity','quantity',now(),'{}')").bind(u(1)).bind(u(10)).bind(u(6)).execute(db).await?;
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(4))
        .bind(u(6))
        .execute(db)
        .await?;
    for (id, q) in [(20, "qualified"), (21, "quarantined")] {
        sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
            VALUES($1,$2,$3,$4,$5,'quantity',$6,5,101)").bind(u(1)).bind(u(id)).bind(u(4)).bind(u(6)).bind(u(10)).bind(q).execute(db).await?;
    }
    Ok(())
}
fn line(bucket: u128, qty: &str) -> Value {
    json!({"warehouse_id":u(4),"sku_id":u(6),"base_qty":qty,"loss_bucket_id":u(bucket),"responsible_member_id":u(2),
        "reason":"外包装破损","loss_reason_code":"damaged","evidence_ref":"photo/damage"})
}
async fn create(db: &PgPool, key: &str, lines: &[Value]) -> Result<Uuid, Error> {
    let input =
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":lines})).unwrap();
    let d = loss::create(db, cmd(key, false), input).await?;
    Ok(serde_json::from_value(d["id"].clone()).unwrap())
}
async fn step(
    db: &PgPool,
    key: &str,
    doc: Uuid,
    version: i64,
    action: Action,
    reviewer: bool,
) -> Result<Value, Error> {
    loss::transition(
        db,
        cmd(key, reviewer),
        doc,
        action,
        Decision {
            expected_version: version,
            reason: Some("现场复核".into()),
        },
    )
    .await
}
async fn edit(
    db: &PgPool,
    key: &str,
    doc: Uuid,
    version: i64,
    rows: &[Value],
    reviewer: bool,
) -> Result<Value, Error> {
    let body = json!({"expected_version":version,"business_date":"2026-11-27","lines":rows});
    loss::edit(
        db,
        cmd(key, reviewer),
        doc,
        serde_json::from_value(body).unwrap(),
    )
    .await
}
#[sqlx::test(migrations = "../../migrations")]
async fn loss_approval_binds_version_source_quality_and_evidence(db: PgPool) -> sqlx::Result<()> {
    setup(&db).await?;
    let mut partial = line(21, "2");
    partial.as_object_mut().unwrap().remove("loss_bucket_id");
    let draft = create(&db, "draft", &[partial]).await.unwrap();
    assert!(matches!(
        step(&db, "send", draft, 1, Action::Submit, false).await,
        Err(Error::Invalid)
    ));
    edit(&db, "add", draft, 1, &[line(20, "2")], false)
        .await
        .unwrap();
    step(&db, "send", draft, 2, Action::Submit, false)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, "own", draft, 3, Action::Approve, false).await,
        Err(Error::Denied)
    ));
    step(&db, "reject", draft, 3, Action::Reject, true)
        .await
        .unwrap();
    step(&db, "resend", draft, 4, Action::Submit, false)
        .await
        .unwrap();
    step(&db, "approve", draft, 5, Action::Approve, true)
        .await
        .unwrap();
    assert!(matches!(
        edit(&db, "swap", draft, 6, &[line(21, "2")], false).await,
        Err(Error::State)
    ));
    assert!(
        sqlx::query("UPDATE stock_doc_line SET loss_bucket_id=$2 WHERE doc_id=$1")
            .bind(draft)
            .bind(u(21))
            .execute(&db)
            .await
            .is_err()
    );
    step(&db, "withdraw", draft, 6, Action::WithdrawApproval, false)
        .await
        .unwrap();
    edit(&db, "swap", draft, 7, &[line(21, "2")], false)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, "stale", draft, 6, Action::Post, false).await,
        Err(Error::Version)
    ));
    step(&db, "resubmit", draft, 8, Action::Submit, false)
        .await
        .unwrap();
    step(&db, "latest", draft, 9, Action::Approve, true)
        .await
        .unwrap();
    let snapshots:Vec<Value>=sqlx::query_scalar("SELECT reviewed_content FROM stock_doc_approval_history WHERE doc_id=$1 AND action='approve' ORDER BY doc_version").bind(draft).fetch_all(&db).await?;
    assert_eq!(snapshots[0]["lines"][0]["loss_bucket_id"], json!(u(20)));
    assert_eq!(snapshots[1]["lines"][0]["quality"], "quarantined");
    let (a, b) = tokio::join!(
        step(&db, "post", draft, 10, Action::Post, false),
        step(&db, "post", draft, 10, Action::Post, false)
    );
    let posted = a.unwrap();
    assert_eq!(posted, b.unwrap());
    let bucket: (Uuid, i64, i64) =
        sqlx::query_as("SELECT bucket_id,delta_qty::bigint,delta_value FROM stock_entry")
            .fetch_one(&db)
            .await?;
    assert_eq!(bucket, (u(21), -2, -40));
    let totals:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT value FROM stock_balance WHERE quality='qualified'),(SELECT count(*) FROM outbox),
        (SELECT count(*) FROM trade_posting),(SELECT count(*) FROM report_dirty)").fetch_one(&db).await?;
    assert_eq!(totals, (101, 0, 0, 1));
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(2))
        .execute(&db)
        .await?;
    assert!(matches!(
        step(&db, "post", draft, 10, Action::Post, false).await,
        Err(Error::Hidden)
    ));
    Ok(())
}
#[sqlx::test(migrations = "../../migrations")]
async fn loss_frozen_and_reserved_stock_roll_back_all_legs(db: PgPool) -> sqlx::Result<()> {
    setup(&db).await?;
    let doc = create(&db, "draft", &[line(21, "1"), line(20, "2"), line(20, "3")])
        .await
        .unwrap();
    step(&db, "submit", doc, 1, Action::Submit, false)
        .await
        .unwrap();
    step(&db, "approve", doc, 2, Action::Approve, true)
        .await
        .unwrap();
    sqlx::query("UPDATE stock_balance SET reserved=1 WHERE id=$1")
        .bind(u(20))
        .execute(&db)
        .await?;
    assert!(matches!(
        step(&db, "post", doc, 3, Action::Post, false).await,
        Err(Error::Insufficient)
    ));
    let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT sum(value)::bigint,sum(on_hand)::bigint,(SELECT count(*) FROM posting),(SELECT count(*) FROM report_dirty) FROM stock_balance")
        .fetch_one(&db).await?;
    assert_eq!(counts, (202, 10, 0, 0));
    sqlx::query("UPDATE stock_balance SET reserved=0 WHERE id=$1")
        .bind(u(20))
        .execute(&db)
        .await?;
    let freeze = Uuid::now_v7();
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,'freeze','count_adjust','draft',current_date,$3)")
        .bind(u(1)).bind(freeze).bind(u(2)).execute(&db).await?;
    sqlx::query("INSERT INTO count_scope(org_id,id,count_doc_id,warehouse_id,sku_id,state,frozen_at,created_by,frozen_by) VALUES($1,$2,$3,$4,$5,'frozen',now(),$6,$6)")
        .bind(u(1)).bind(u(30)).bind(freeze).bind(u(4)).bind(u(6)).bind(u(2)).execute(&db).await?;
    assert!(matches!(
        step(&db, "post", doc, 3, Action::Post, false).await,
        Err(Error::Frozen)
    ));
    sqlx::query("UPDATE count_scope SET state='released',released_at=now(),released_by=frozen_by,released_reason='复核完成'")
        .execute(&db)
        .await?;
    step(&db, "post", doc, 3, Action::Post, false)
        .await
        .unwrap();
    let values:Vec<i64>=sqlx::query_scalar("SELECT -e.delta_value FROM stock_entry e JOIN stock_doc_line l ON l.id=e.doc_line_id ORDER BY l.line_no").fetch_all(&db).await?;
    assert_eq!(values, [20, 40, 61]);
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn mixed_warehouse_losses_hide_old_reviews_and_require_whole_document_access(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db).await?;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,'B','乙仓','Asia/Shanghai','saleable')")
        .bind(u(1)).bind(u(40)).execute(&db).await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(2))
        .bind(u(40))
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(40))
        .bind(u(6))
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
        VALUES($1,$2,$3,$4,$5,'quantity','quarantined',5,500)").bind(u(1)).bind(u(41)).bind(u(40)).bind(u(6)).bind(u(10)).execute(&db).await?;
    let other = line(41, "1");
    assert!(matches!(
        create(&db, "wrong", std::slice::from_ref(&other)).await,
        Err(Error::Invalid)
    ));
    let hidden =
        serde_json::from_value(json!({"business_date":"2026-11-27","lines":[other]})).unwrap();
    assert!(matches!(
        loss::create(&db, cmd("guess", true), hidden).await,
        Err(Error::Hidden)
    ));
    let mut remote = line(41, "1");
    remote["warehouse_id"] = json!(u(40));
    let doc = create(&db, "multi", &[line(20, "1"), remote])
        .await
        .unwrap();
    step(&db, "submit", doc, 1, Action::Submit, false)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, "partial", doc, 2, Action::Approve, true).await,
        Err(Error::Hidden)
    ));
    let read = include_str!("../../http/sql/losses.sql");
    let view: (Uuid, Value) = sqlx::query_as(read)
        .bind(u(1))
        .bind(u(8))
        .bind(Some("submitted"))
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(Some(doc))
        .bind(1i64)
        .bind(None::<String>)
        .bind("loss")
        .fetch_one(&db)
        .await?;
    assert_eq!(view.1["coverage"], "partial");
    assert_eq!(view.1["allowed_actions"], json!([]));
    step(&db, "withdraw", doc, 2, Action::WithdrawApproval, false)
        .await
        .unwrap();
    edit(&db, "move", doc, 3, &[line(21, "1")], false)
        .await
        .unwrap();
    step(&db, "submit-again", doc, 4, Action::Submit, false)
        .await
        .unwrap();
    let history: Vec<Value> = sqlx::query_scalar(include_str!("../../http/sql/loss_history.sql"))
        .bind(u(1))
        .bind(u(8))
        .bind(doc)
        .fetch_all(&db)
        .await?;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["version"], 5);
    step(&db, "review", doc, 5, Action::Approve, true)
        .await
        .unwrap();
    step(&db, "back", doc, 6, Action::WithdrawApproval, true)
        .await
        .unwrap();
    edit(&db, "by-reviewer", doc, 7, &[line(21, "2")], true)
        .await
        .unwrap();
    step(&db, "send-last", doc, 8, Action::Submit, false)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, "review-own-edit", doc, 9, Action::Approve, true).await,
        Err(Error::Denied)
    ));
    step(&db, "cancel", doc, 9, Action::Cancel, false)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, "cancelled", doc, 10, Action::Submit, false).await,
        Err(Error::State)
    ));
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn loss_upgrade_recovers_proven_bucket_and_requires_new_review_for_old_approval(
    db: PgPool,
) -> sqlx::Result<()> {
    static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
    let baseline = &MIGRATIONS.iter().next().expect("baseline migration").sql;
    let review_start = baseline
        .find("ALTER TABLE stock_doc ADD COLUMN last_edited_by")
        .expect("loss review schema in the consolidated baseline");
    let (before_review, after_review) = baseline.split_at(review_start);
    sqlx::raw_sql(before_review).execute(&db).await?;
    setup(&db).await?;
    // The old schema allowed posted losses without an explicit source on their document line.
    for (doc, line, posted) in [(u(50), u(51), true), (u(52), u(53), false)] {
        let mut tx = db.begin().await?;
        sqlx::query("INSERT INTO stock_doc(org_id,id,kind,doc_no,status,business_date,created_by,approved_by)
            VALUES($1,$2,'loss',$3,'approved',current_date,$4,$5)").bind(u(1)).bind(doc).bind(doc.to_string()).bind(u(2)).bind(u(8)).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO stock_doc_line(org_id,id,doc_id,line_no,warehouse_id,sku_id,lot_id,tracking_mode,base_qty,unit_code,unit_qty,sku_description)
            VALUES($1,$2,$3,1,$4,$5,$6,'quantity',1,'件',1,'旧商品')").bind(u(1)).bind(line).bind(doc).bind(u(4)).bind(u(6)).bind(u(10)).execute(&mut *tx).await?;
        if posted {
            sqlx::query("INSERT INTO posting(org_id,id,doc_id,posted_by,posted_at) VALUES($1,$2,$3,$4,now())")
                .bind(u(1)).bind(u(55)).bind(doc).bind(u(2)).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO stock_entry(org_id,id,posting_id,doc_id,doc_line_id,leg_no,bucket_id,warehouse_id,quality,sku_id,lot_id,delta_qty,delta_value,posted_at)
                VALUES($1,$2,$3,$4,$5,1,$6,$7,'quarantined',$8,$9,-1,-20,now())").bind(u(1)).bind(u(56)).bind(u(55)).bind(doc).bind(line).bind(u(21)).bind(u(4)).bind(u(6)).bind(u(10)).execute(&mut *tx).await?;
            sqlx::query("UPDATE stock_doc SET status='posted' WHERE id=$1")
                .bind(doc)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE posting SET sealed_at=clock_timestamp() WHERE id=$1")
                .bind(u(55))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
    let mut tx = db.begin().await?;
    sqlx::raw_sql(after_review).execute(&mut *tx).await?;
    tx.commit().await?;
    for migration in MIGRATIONS.iter().skip(1) {
        sqlx::raw_sql(&migration.sql).execute(&db).await?;
    }
    let buckets: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT loss_bucket_id FROM stock_doc_line ORDER BY id")
            .fetch_all(&db)
            .await?;
    assert_eq!(buckets, [Some(u(21)), None]);
    assert!(matches!(
        step(&db, "old-post", u(52), 1, Action::Post, false).await,
        Err(Error::State)
    ));
    step(&db, "withdraw", u(52), 1, Action::WithdrawApproval, false)
        .await
        .unwrap();
    edit(&db, "fix", u(52), 2, &[line(21, "1")], false)
        .await
        .unwrap();
    step(&db, "submit", u(52), 3, Action::Submit, false)
        .await
        .unwrap();
    step(&db, "approve", u(52), 4, Action::Approve, true)
        .await
        .unwrap();
    step(&db, "now-post", u(52), 5, Action::Post, false)
        .await
        .unwrap();
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn competing_loss_reversals_restore_all_lines_exactly_once(db: PgPool) -> sqlx::Result<()> {
    use psi_application::reversal::{self, Action as Correction, Decision as Review, Draft};
    setup(&db).await?;
    let loss = create(&db, "loss", &[line(20, "2"), line(21, "2")])
        .await
        .unwrap();
    for (key, version, action, supervisor) in [
        ("submit", 1, Action::Submit, false),
        ("approve", 2, Action::Approve, true),
        ("book", 3, Action::Post, false),
    ] {
        step(&db, key, loss, version, action, supervisor)
            .await
            .unwrap();
    }
    let source = sqlx::query_scalar("SELECT id FROM posting WHERE doc_id=$1")
        .bind(loss)
        .fetch_one(&db)
        .await?;
    let review = |version| Review {
        expected_version: version,
        reason: Some("复核原件".into()),
    };
    let mut approved = Vec::new();
    for key in ["cancelled", "first", "second"] {
        let draft = reversal::create(
            &db,
            cmd(key, false),
            Draft {
                original_posting_id: source,
                original_line_ids: None,
                expected_opening_version: None,
                replacement: None,
                business_date: "2026-11-27".parse().unwrap(),
                reason: "重复登记".into(),
                evidence_ref: None,
            },
        )
        .await
        .unwrap();
        let id: Uuid = serde_json::from_value(draft["id"].clone()).unwrap();
        assert_eq!(draft["original_line_ids"].as_array().unwrap().len(), 2);
        if key == "cancelled" {
            let (_, cancelled) =
                reversal::act(&db, cmd(key, false), id, Correction::Cancel, review(1))
                    .await
                    .unwrap();
            assert_eq!(cancelled["status"], "cancelled");
        } else {
            assert!(matches!(
                reversal::act(&db, cmd(key, false), id, Correction::Approve, review(1)).await,
                Err(Error::Denied)
            ));
            reversal::act(&db, cmd(key, true), id, Correction::Approve, review(1))
                .await
                .unwrap();
            approved.push(id);
        }
    }
    let correction = approved[0];
    let history: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT action,from_status,to_status,doc_version
        FROM stock_doc_approval_history WHERE doc_id=$1 ORDER BY doc_version",
    )
    .bind(correction)
    .fetch_all(&db)
    .await?;
    assert_eq!(
        history,
        [
            (
                String::from("submit"),
                String::from("draft"),
                String::from("submitted"),
                2
            ),
            (
                String::from("approve"),
                String::from("submitted"),
                String::from("approved"),
                3
            )
        ]
    );
    // Fail only on the second bucket. The first stock update and ledger insert have already run.
    sqlx::raw_sql("CREATE FUNCTION fail_last_leg() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.bucket_id='00000000-0000-0000-0000-000000000015' AND NEW.delta_qty>0 THEN
        RAISE EXCEPTION 'last reversal leg rejected'; END IF; RETURN NEW; END $$;
        CREATE TRIGGER inject_failure BEFORE INSERT ON stock_entry FOR EACH ROW EXECUTE FUNCTION fail_last_leg()")
        .execute(&db).await?;
    let post = |key, id| reversal::act(&db, cmd(key, false), id, Correction::Post, review(3));
    assert!(matches!(
        post("first", approved[0]).await,
        Err(Error::Database(_))
    ));
    let counts=sqlx::query_as::<_,(i64,i64,i64,i64,i64,i64,i64,i64)>("SELECT
        (SELECT count(*) FROM posting),(SELECT count(*) FROM stock_entry),
        (SELECT count(*) FROM reversal_source WHERE effective_posting_id IS NOT NULL),
        (SELECT sum(on_hand)::bigint FROM stock_balance),(SELECT sum(value)::bigint FROM stock_balance),
        (SELECT count(*) FROM command_result WHERE command_type='reversal.post'),
        (SELECT count(*) FROM audit_event WHERE action='reversal.post'),
        (SELECT count(*) FROM outbox)").fetch_one(&db).await?;
    assert_eq!(counts, (1, 2, 0, 6, 122, 0, 0, 0));
    sqlx::query("DROP TRIGGER inject_failure ON stock_entry")
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(post("first", approved[0]), post("second", approved[1]));
    let (winner, key, body, loser) = match (a, b) {
        (Ok((200, body)), Err(Error::AlreadyReversed(Some(id)))) if id == approved[0] => {
            (id, "first", body, approved[1])
        }
        (Err(Error::AlreadyReversed(Some(id))), Ok((200, body))) if id == approved[1] => {
            (id, "second", body, approved[0])
        }
        other => panic!("unexpected competing results: {other:?}"),
    };
    assert_eq!(post(key, winner).await.unwrap().1, body);
    assert!(
        matches!(post("again",loser).await,Err(Error::AlreadyReversed(Some(id))) if id==winner)
    );
    let balances: Vec<(i64, i64)> =
        sqlx::query_as("SELECT on_hand::bigint,value FROM stock_balance ORDER BY id")
            .fetch_all(&db)
            .await?;
    assert_eq!(balances, [(5, 101), (5, 101)]);
    let evidence:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM stock_entry),
        (SELECT count(*) FROM reversal_source WHERE effective_posting_id IS NOT NULL),
        (SELECT count(*) FROM audit_event WHERE action='reversal.post'),(SELECT count(*) FROM outbox)").fetch_one(&db).await?;
    assert_eq!(evidence, (4, 2, 1, 0));
    assert!(
        sqlx::query("DELETE FROM reversal_source WHERE org_id=$1 AND doc_id=$2")
            .bind(u(1))
            .bind(winner)
            .execute(&db)
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(2))
        .execute(&db)
        .await?;
    assert!(matches!(post(key, winner).await, Err(Error::Hidden)));
    Ok(())
}
