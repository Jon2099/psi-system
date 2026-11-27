use super::{bucket, cmd, confirmed, pick, release, req, sales, setup, u};
use psi_application::{
    command::{Command, Error},
    count::{self, Action, Change, Target},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

async fn start(db: &PgPool, warehouses: &[u128]) -> (Uuid, Vec<Uuid>) {
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_operator' FROM member")
        .execute(db)
        .await
        .unwrap();
    let input = count::Create {
        business_date: "2026-11-27".parse().unwrap(),
        scopes: warehouses
            .iter()
            .map(|&n| Target {
                warehouse_id: u(n),
                sku_id: u(6),
            })
            .collect(),
    };
    let doc = count::create(db, cmd("start-count"), input).await.unwrap();
    let id = serde_json::from_value(doc["id"].clone()).unwrap();
    step(db, id, 1, Action::Freeze, cmd("freeze"))
        .await
        .unwrap();
    let scopes = sqlx::query_scalar(
        "SELECT id FROM count_scope WHERE count_doc_id=$1 ORDER BY warehouse_id",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .unwrap();
    (id, scopes)
}

async fn step(
    db: &PgPool,
    doc: Uuid,
    version: i64,
    action: Action,
    actor: Command<'_>,
) -> Result<Value, Error> {
    count::transition(
        db,
        actor,
        doc,
        action,
        Change {
            expected_version: version,
            reason: Some("核实库存".into()),
            estimates: vec![],
        },
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_shortage_requires_supervised_reservation_release(db: PgPool) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    bucket(&db, 10, "quantity", 5, None, "2026-11-01").await?;
    let (order, line) = confirmed(&db, "order", "4").await;
    let r = sales::reserve(&db, cmd("reserve"), order, req(line, 2, "4"))
        .await
        .unwrap();
    let (doc, scopes) = start(&db, &[4]).await;
    let readings=serde_json::from_value(json!({"expected_version":2,"results":[{"scope_id":scopes[0],"bucket_id":u(110),"actual_qty":"2"}]})).unwrap();
    count::record(&db, cmd("read"), doc, readings)
        .await
        .unwrap();
    assert!(matches!(
        step(&db, doc, 3, Action::Submit, cmd("submit")).await,
        Err(Error::Insufficient)
    ));
    let reservation = pick(&r, 0);
    assert!(matches!(
        sales::release(&db, cmd("release"), reservation, release(1, 3, "2")).await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_role SELECT org_id,id,'warehouse_supervisor' FROM member")
        .execute(&db)
        .await?;
    sales::release(&db, cmd("release"), reservation, release(1, 3, "2"))
        .await
        .unwrap();
    step(&db, doc, 3, Action::Submit, cmd("submit"))
        .await
        .unwrap();
    let reserved: i64 = sqlx::query_scalar("SELECT reserved::bigint FROM stock_balance")
        .fetch_one(&db)
        .await?;
    assert_eq!(reserved, 2);
    Ok(())
}

#[sqlx::test(migrations = "../../migrations")]
async fn empty_scopes_require_explicit_observations_and_replay_checks_all_grants(
    db: PgPool,
) -> sqlx::Result<()> {
    setup(&db, "quantity", false).await?;
    sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) SELECT id,$1,'WH2','空仓','Asia/Shanghai','saleable' FROM organization")
        .bind(u(40)).execute(&db).await?;
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(2))
        .bind(u(40))
        .execute(&db)
        .await?;
    let (doc, scopes) = start(&db, &[4, 40]).await;
    sqlx::query(
        "INSERT INTO member(org_id,id,issuer,subject) VALUES($1,$2,'https://issuer.test',$3)",
    )
    .bind(u(1))
    .bind(u(8))
    .bind(u(9).to_string())
    .execute(&db)
    .await?;
    sqlx::query("INSERT INTO member_role VALUES($1,$2,'warehouse_supervisor')")
        .bind(u(1))
        .bind(u(8))
        .execute(&db)
        .await?;
    let supervisor = |key| Command {
        subject: u(9),
        ..cmd(key)
    };
    for wh in [4, 40] {
        sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
            .bind(u(1))
            .bind(u(8))
            .bind(u(wh))
            .execute(&db)
            .await?;
    }
    let record =
        || serde_json::from_value(json!({"expected_version":2,"empty_scope_ids":scopes})).unwrap();
    assert!(matches!(
        step(&db, doc, 2, Action::Confirm, supervisor("confirm")).await,
        Err(Error::State)
    ));
    count::record(&db, cmd("empty"), doc, record())
        .await
        .unwrap();
    sqlx::query("DELETE FROM warehouse_grant WHERE warehouse_id=$1")
        .bind(u(40))
        .execute(&db)
        .await?;
    assert!(matches!(
        count::record(&db, cmd("empty"), doc, record()).await,
        Err(Error::Hidden)
    ));
    assert!(matches!(
        step(&db, doc, 3, Action::Confirm, supervisor("confirm")).await,
        Err(Error::Hidden)
    ));
    sqlx::query("INSERT INTO warehouse_grant VALUES($1,$2,$3)")
        .bind(u(1))
        .bind(u(8))
        .bind(u(40))
        .execute(&db)
        .await?;
    let confirmed = step(&db, doc, 3, Action::Confirm, supervisor("confirm"))
        .await
        .unwrap();
    assert_eq!(confirmed["status"], "completed_no_adjustment");
    let totals:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM posting),(SELECT count(*) FROM count_scope WHERE state='released' AND empty_checked_at IS NOT NULL),(SELECT count(*) FROM outbox)").fetch_one(&db).await?;
    assert_eq!(totals, (0, 2, 0));
    Ok(())
}
