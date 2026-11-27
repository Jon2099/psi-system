use psi_application::{
    command::{Command, Error},
    loss,
    transfer::{self, Action, DraftAction},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
fn u(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn actor(subject: u128, key: &str) -> Command<'_> {
    Command {
        org: u(1),
        subject: u(subject),
        issuer: "https://issuer.test",
        key,
        request_id: "transfer-test",
        correlation_id: None,
    }
}
fn body<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}
async fn setup(db: &PgPool, mode: &str, qty: i64, value: i64) -> sqlx::Result<()> {
    sqlx::raw_sql(include_str!("purchase_fixture.sql"))
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,'TO','收货仓','Asia/Shanghai','saleable')")
        .bind(u(1)).bind(u(7)).execute(db).await?;
    for (member, subject, role) in [
        (8, 9, "warehouse_operator"),
        (18, 19, "warehouse_supervisor"),
    ] {
        sqlx::query(
            "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,'https://issuer.test',$3)",
        )
        .bind(u(1))
        .bind(u(member))
        .bind(u(subject).to_string())
        .execute(db)
        .await?;
        sqlx::query("INSERT INTO member_role VALUES($1,$2,$3)")
            .bind(u(1))
            .bind(u(member))
            .bind(role)
            .execute(db)
            .await?;
        sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
            .bind(u(1))
            .bind(u(member))
            .bind(u(7))
            .execute(db)
            .await?;
    }
    sqlx::query("INSERT INTO member_role VALUES($1,$2,'warehouse_operator')")
        .bind(u(1))
        .bind(u(2))
        .execute(db)
        .await?;
    sqlx::query("UPDATE sku SET tracking_mode=$1")
        .bind(mode)
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO lot(org_id,id,sku_id,tracking_mode,internal_no,first_received_at,label_snapshot) VALUES($1,$2,$3,$4,'A',now(),'{}')")
        .bind(u(1)).bind(u(10)).bind(u(6)).bind(mode).execute(db).await?;
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(4))
        .bind(u(6))
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,tracking_mode,quality,on_hand,value)
        VALUES($1,$2,$3,$4,$5,$6,'qualified',$7,$8)").bind(u(1)).bind(u(11)).bind(u(4)).bind(u(6)).bind(u(10)).bind(mode).bind(qty).bind(value).execute(db).await?;
    Ok(())
}
async fn draft(db: &PgPool, key: &str, qty: &str) -> (Uuid, Uuid) {
    let d=transfer::create(db,actor(3,key),body(json!({"business_date":"2026-11-27","source_warehouse_id":u(4),"destination_warehouse_id":u(7),
        "lines":[{"bucket_id":u(11),"base_qty":qty}]}))).await.unwrap();
    (body(d["id"].clone()), body(d["line_ids"][0].clone()))
}
async fn dispatch(db: &PgPool, doc: Uuid, subject: u128, key: &str) -> Result<Value, Error> {
    transfer::change(
        db,
        actor(subject, key),
        doc,
        DraftAction::Dispatch,
        body(json!({"expected_version":1})),
    )
    .await
}
fn portion(line: Uuid, v: i64, qty: &str, action: Action) -> transfer::Settlement {
    let mut value = json!({"dispatch_line_id":line,"expected_version":v,"base_qty":qty,"business_date":"2026-11-28"});
    if action != Action::Receive {
        value["reason"] = json!("现场交接记录")
    }
    if action == Action::Loss {
        value["evidence_ref"] = json!("handover/shortage");
        value["responsible_member_id"] = json!(u(8));
    }
    body(value)
}
#[sqlx::test(migrations = "../../migrations")]
async fn cumulative_costs_scope_and_supervised_transit_shortage(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "lot", 3, 1).await?;
    let (doc, line) = draft(&db, "draft", "3").await;
    assert!(matches!(
        dispatch(&db, doc, 9, "bad").await,
        Err(Error::Hidden)
    ));
    dispatch(&db, doc, 3, "send").await.unwrap();
    let action = Action::Receive;
    assert!(matches!(
        transfer::settle(
            &db,
            actor(3, "wrong"),
            doc,
            action,
            portion(line, 1, "1", action)
        )
        .await,
        Err(Error::Hidden)
    ));
    let (a, b) = tokio::join!(
        transfer::settle(
            &db,
            actor(9, "same"),
            doc,
            action,
            portion(line, 1, "1", action)
        ),
        transfer::settle(
            &db,
            actor(9, "same"),
            doc,
            action,
            portion(line, 1, "1", action)
        )
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let back = Action::SendBack;
    transfer::settle(
        &db,
        actor(3, "back"),
        doc,
        back,
        portion(line, 2, "1", back),
    )
    .await
    .unwrap();
    let loss_action = Action::Loss;
    let loss = transfer::settle(
        &db,
        actor(9, "loss"),
        doc,
        loss_action,
        portion(line, 3, "1", loss_action),
    )
    .await
    .unwrap();
    let loss_id: Uuid = body(loss["id"].clone());
    let decide = |v| body(json!({"expected_version":v}));
    loss::transition(
        &db,
        actor(9, "sub"),
        loss_id,
        loss::Action::Submit,
        decide(1),
    )
    .await
    .unwrap();
    assert!(matches!(
        loss::transition(
            &db,
            actor(9, "early"),
            loss_id,
            loss::Action::Post,
            decide(2)
        )
        .await,
        Err(Error::State)
    ));
    loss::transition(
        &db,
        actor(19, "approve"),
        loss_id,
        loss::Action::Approve,
        decide(2),
    )
    .await
    .unwrap();
    loss::transition(
        &db,
        actor(9, "write-off"),
        loss_id,
        loss::Action::Post,
        decide(3),
    )
    .await
    .unwrap();
    let costs:Vec<(String,i64)>=sqlx::query_as("SELECT d.kind,e.delta_value FROM stock_entry e JOIN stock_doc d ON (d.org_id,d.id)=(e.org_id,e.doc_id) WHERE e.leg_no=1 ORDER BY e.posted_at").fetch_all(&db).await?;
    assert_eq!(
        costs,
        [
            ("transfer_dispatch".into(), -1),
            ("transfer_receive".into(), 0),
            ("transfer_back".into(), -1),
            ("loss".into(), 0)
        ]
    );
    let totals: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT received::bigint,sent_back::bigint,lost::bigint,version FROM transfer_line",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(totals, (1, 1, 1, 4));
    assert!(transfer::archive_next(&db).await?);
    assert!(!transfer::archive_next(&db).await?);
    assert!(matches!(
        transfer::settle(
            &db,
            actor(9, "excess"),
            doc,
            action,
            portion(line, 4, "1", action)
        )
        .await,
        Err(Error::Insufficient)
    ));
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1")
        .bind(u(8))
        .execute(&db)
        .await?;
    assert!(matches!(
        transfer::settle(
            &db,
            actor(9, "same"),
            doc,
            action,
            portion(line, 1, "1", action)
        )
        .await,
        Err(Error::Hidden)
    ));
    let no_finance: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM outbox)+(SELECT count(*) FROM trade_posting)",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(no_finance, 0);
    // Undo each effective handover in reverse order, including an archived transit shortage.
    use psi_application::reversal;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3),($1,$4,$5)")
        .bind(u(1))
        .bind(u(8))
        .bind(u(7))
        .bind(u(18))
        .bind(u(4))
        .execute(&db)
        .await?;
    let sources: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT d.kind,p.id FROM posting p JOIN stock_doc d
        ON (d.org_id,d.id)=(p.org_id,p.doc_id) ORDER BY p.posted_at DESC",
    )
    .fetch_all(&db)
    .await?;
    let mut corrections = Vec::new();
    for (kind, source) in sources {
        let user = match kind.as_str() {
            "loss" | "transfer_receive" => 9,
            _ => 3,
        };
        let draft = reversal::create(
            &db,
            actor(user, &kind),
            body(json!({"original_posting_id":source,
            "reason":"交接记录错误","business_date":"2026-11-29"})),
        )
        .await
        .unwrap();
        corrections.push((kind, user, body::<Uuid>(draft["id"].clone())));
    }
    let dispatch_correction = corrections.last().unwrap().2;
    let decision = |version| reversal::Decision {
        expected_version: version,
        reason: None,
    };
    sqlx::query("DELETE FROM warehouse_grant WHERE member_id=$1 AND warehouse_id=$2")
        .bind(u(18))
        .bind(u(7))
        .execute(&db)
        .await?;
    let partial = reversal::act(
        &db,
        actor(19, "check-visible"),
        dispatch_correction,
        reversal::Action::Approve,
        decision(1),
    )
    .await;
    assert!(
        matches!(partial,Err(Error::ReversalDependency(ref details)) if details["coverage"]=="partial"
        && details["blocking_refs"].as_array().unwrap().len()==1 && details["blocking_refs"][0]["kind"]=="transfer_back")
    );
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(18))
        .bind(u(7))
        .execute(&db)
        .await?;
    let blocked = reversal::act(
        &db,
        actor(19, "check-dependencies"),
        dispatch_correction,
        reversal::Action::Approve,
        decision(1),
    )
    .await;
    assert!(
        matches!(blocked,Err(Error::ReversalDependency(ref refs)) if refs["blocking_refs"].as_array().unwrap().len()==3)
    );
    for (kind, user, id) in corrections {
        reversal::act(
            &db,
            actor(19, &kind),
            id,
            reversal::Action::Approve,
            decision(1),
        )
        .await
        .unwrap();
        reversal::act(
            &db,
            actor(user, &kind),
            id,
            reversal::Action::Post,
            decision(3),
        )
        .await
        .unwrap();
        if kind == "loss" {
            let restored:(bool,i64,i64)=sqlx::query_as("SELECT w.enabled,b.on_hand::bigint,t.lost::bigint FROM transfer_line t
                JOIN warehouse w ON w.id=t.transit_warehouse_id JOIN stock_balance b ON b.warehouse_id=w.id").fetch_one(&db).await?;
            assert_eq!(restored, (true, 1, 0));
        }
    }
    let original: (i64, i64) =
        sqlx::query_as("SELECT on_hand::bigint,value FROM stock_balance WHERE id=$1")
            .bind(u(11))
            .fetch_one(&db)
            .await?;
    assert_eq!(original, (3, 1));
    assert!(transfer::archive_next(&db).await?);
    let (id, summary): (Uuid, Value) = sqlx::query_as(include_str!("../../http/sql/transfers.sql"))
        .bind(u(1))
        .bind(u(2))
        .bind("reversed")
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(doc)
        .bind(1_i64)
        .bind(None::<String>)
        .bind("transfer_dispatch")
        .fetch_one(&db)
        .await?;
    assert_eq!(id, doc);
    assert_eq!(summary["allowed_actions"], json!([]));
    assert_eq!(summary["progress"], "reversed");
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn serial_identity_survives_freeze_and_recalled_arrival(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "serial", 1, 800).await?;
    let (doc, line) = draft(&db, "draft", "1").await;
    let abandoned = draft(&db, "extra", "1").await.0;
    dispatch(&db, doc, 3, "send").await.unwrap();
    assert!(matches!(
        dispatch(&db, abandoned, 3, "no-stock").await,
        Err(Error::Insufficient)
    ));
    transfer::change(
        &db,
        actor(3, "cancel"),
        abandoned,
        DraftAction::Cancel,
        body(json!({"expected_version":1,"reason":"重复登记"})),
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO stock_control VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(7))
        .bind(u(6))
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO stock_doc(org_id,id,doc_no,kind,status,business_date,created_by) VALUES($1,$2,'CT','count_adjust','draft',current_date,$3)").bind(u(1)).bind(u(60)).bind(u(8)).execute(&db).await?;
    sqlx::query("INSERT INTO count_scope(org_id,id,count_doc_id,warehouse_id,sku_id,state,created_by,frozen_by,frozen_at)
        VALUES($1,$2,$3,$4,$5,'frozen',$6,$6,now())").bind(u(1)).bind(u(61)).bind(u(60)).bind(u(7)).bind(u(6)).bind(u(8)).execute(&db).await?;
    let action = Action::Receive;
    assert!(matches!(
        transfer::settle(
            &db,
            actor(9, "receive"),
            doc,
            action,
            portion(line, 1, "1", action)
        )
        .await,
        Err(Error::Frozen)
    ));
    sqlx::query("UPDATE count_scope SET state='released',released_by=created_by,released_at=now(),released_reason='已核对'").execute(&db).await?;
    sqlx::query("UPDATE lot SET recall_status='blocked'")
        .execute(&db)
        .await?;
    let reply = transfer::settle(
        &db,
        actor(9, "receive"),
        doc,
        action,
        portion(line, 1, "1", action),
    )
    .await
    .unwrap();
    assert_eq!(reply["quality"], "quarantined");
    let active: Vec<(Uuid, Uuid, i64)> =
        sqlx::query_as("SELECT warehouse_id,lot_id,value FROM stock_balance WHERE on_hand>0")
            .fetch_all(&db)
            .await?;
    assert_eq!(active, [(u(7), u(10), 800)]);
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn separate_dispatches_keep_original_cost_after_source_revaluation(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "lot", 4, 1000).await?;
    let (first, first_line) = draft(&db, "draft-a", "2").await;
    dispatch(&db, first, 3, "send-a").await.unwrap();
    // Add two more of the same lot at a higher price. The first two units are already in transit.
    sqlx::query("UPDATE stock_balance SET on_hand=on_hand+2,value=value+1500 WHERE id=$1")
        .bind(u(11))
        .execute(&db)
        .await?;
    let (second, second_line) = draft(&db, "draft-b", "2").await;
    dispatch(&db, second, 3, "send-b").await.unwrap();
    let action = Action::Receive;
    let (a, b) = tokio::join!(
        transfer::settle(
            &db,
            actor(9, "land-a"),
            first,
            action,
            portion(first_line, 1, "1", action)
        ),
        transfer::settle(
            &db,
            actor(9, "land-b"),
            second,
            action,
            portion(second_line, 1, "1", action)
        )
    );
    a.unwrap();
    b.unwrap();
    let costs:Vec<(Uuid,i64,i64)>=sqlx::query_as("SELECT t.dispatch_line_id,b.on_hand::bigint,b.value FROM transfer_line t
        JOIN stock_balance b ON (b.org_id,b.warehouse_id)=(t.org_id,t.transit_warehouse_id) ORDER BY t.dispatch_line_id").fetch_all(&db).await?;
    assert_eq!(costs, [(first_line, 1, 250), (second_line, 1, 500)]);
    let forged =
        sqlx::query("UPDATE transfer_line SET lost=1,version=version+1 WHERE dispatch_line_id=$1")
            .bind(first_line)
            .execute(&db)
            .await;
    assert!(forged.is_err());
    Ok(())
}
