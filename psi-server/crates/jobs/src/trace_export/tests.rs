use super::{cleanup_next, run_next, storage};
use object_store::{ObjectStore, memory::InMemory};
use psi_application::{
    command::{Command, Error},
    trace_export::{Export, Request, request},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[sqlx::test(migrations = "../../migrations")]
async fn snapshot_and_download_scope_follow_distinct_transactions(
    db: PgPool,
) -> anyhow::Result<()> {
    let [org, member, subject, first, second, sku, lot, recall] =
        std::array::from_fn(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organization(id,name) VALUES('{org}','Test');
         INSERT INTO member(org_id,id,issuer,subject,cost_access) VALUES
             ('{org}','{member}','test-issuer','{subject}',true);
         INSERT INTO member_role VALUES('{org}','{member}','warehouse_operator');
         INSERT INTO member_capability VALUES
             ('{org}','{member}','trace.export'),('{org}','{member}','recall.contact.read');
         INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES
             ('{org}','{first}','A','First','Asia/Shanghai','saleable'),
             ('{org}','{second}','B','Second','Asia/Shanghai','saleable');
         INSERT INTO warehouse_grant VALUES ('{org}','{member}','{first}'),('{org}','{member}','{second}');
         INSERT INTO sku(org_id,id,code,name,specification,base_unit,qty_scale,
             expiry_required,shelf_life_rule,rule_version,min_receipt_days,min_ship_days,warning_days)
         VALUES('{org}','{sku}','TEST','Test','Test','EA',0,false,'{{}}',1,0,0,0);
         INSERT INTO sku_unit VALUES('{org}','{sku}','EA','fixed',1);
         INSERT INTO stock_control SELECT org_id,id,'{sku}' FROM warehouse WHERE org_id='{org}';
         INSERT INTO lot(org_id,id,sku_id,internal_no,label_snapshot,first_received_at)
         VALUES('{org}','{lot}','{sku}','LOT','{{}}',now());
         INSERT INTO stock_balance(org_id,id,warehouse_id,sku_id,lot_id,quality,on_hand,value)
         SELECT org_id,gen_random_uuid(),id,'{sku}','{lot}','qualified',4,123 FROM warehouse WHERE org_id='{org}';
         INSERT INTO recall_case(org_id,id,case_no,status,reason,created_by,activated_at)
         VALUES('{org}','{recall}','RECALL','active','Test','{member}',now());
         INSERT INTO recall_lot(org_id,case_id,lot_id) VALUES('{org}','{recall}','{lot}');"
    ))
    .execute(&db)
    .await?;
    let enqueue = |key, warehouses, cost, contacts| {
        request(
            &db,
            Command {
                org,
                issuer: "test-issuer",
                subject,
                key,
                request_id: key,
                correlation_id: None,
            },
            lot,
            Request {
                warehouse_ids: warehouses,
                include_cost: cost,
                include_contacts: contacts,
            },
        )
    };
    let id = |reply: Result<Value, Error>| -> anyhow::Result<Uuid> {
        let reply = reply.map_err(|error| anyhow::anyhow!("{error:?}"))?;
        Ok(serde_json::from_value(reply["id"].clone())?)
    };
    let full = id(enqueue("full", vec![first, second], true, true).await)?;
    assert_eq!(
        full,
        id(enqueue("full", vec![second, first, first], true, true).await)?
    );
    let narrow = id(enqueue("narrow", vec![first], false, false).await)?;
    let store = InMemory::new();
    let clock = psi_clock::Clock::default();
    let (one, two) = tokio::join!(run_next(&db, &store, &clock), run_next(&db, &store, &clock));
    assert!(one? && two?);
    assert!(!run_next(&db, &store, &clock).await?);
    let mut reader = db.acquire().await?;
    let job = Export::read(&mut reader, org, member, full)
        .await
        .expect("wide export visible");
    assert_eq!(job.status, "ready");
    assert_eq!(job.contact_cases, Some(vec![recall]));
    let path = storage::key(org, full, job.lease_id.unwrap());
    let content = store.get(&path).await?.bytes().await?;
    assert_eq!(job.sha256.unwrap(), Sha256::digest(&content).to_vec());
    let rows: Vec<Value> = std::str::from_utf8(&content)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    assert_eq!(rows[0]["warehouse_ids"], serde_json::json!([first, second]));
    assert_eq!(rows.iter().filter(|r| r["value_minor"] == "123").count(), 2);
    sqlx::query("UPDATE stock_balance SET value=456 WHERE org_id=$1")
        .bind(org)
        .execute(&db)
        .await?;
    assert_eq!(store.get(&path).await?.bytes().await?, content);

    sqlx::query(
        "DELETE FROM member_capability WHERE org_id=$1 AND capability='recall.contact.read'",
    )
    .bind(org)
    .execute(&db)
    .await?;
    assert!(matches!(
        Export::read(&mut reader, org, member, full).await,
        Err(Error::Denied)
    ));
    sqlx::query("INSERT INTO member_capability VALUES($1,$2,'recall.contact.read')")
        .bind(org)
        .bind(member)
        .execute(&db)
        .await?;
    sqlx::query(
        "UPDATE recall_lot SET released_at=clock_timestamp(),released_by=$2 WHERE org_id=$1",
    )
    .bind(org)
    .bind(member)
    .execute(&db)
    .await?;
    assert!(matches!(
        Export::read(&mut reader, org, member, full).await,
        Err(Error::Denied)
    ));
    let narrowed = Export::read(&mut reader, org, member, narrow)
        .await
        .expect("plain export still visible");
    let narrow_path = storage::key(org, narrow, narrowed.lease_id.unwrap());
    let narrowed_rows = store.get(&narrow_path).await?.bytes().await?;
    assert!(!std::str::from_utf8(&narrowed_rows)?.contains("value_minor"));
    sqlx::query(
        "UPDATE trace_export SET requested_at=now()-interval '25 hours',
        expires_at=now()-interval '1 hour' WHERE org_id=$1 AND id=$2",
    )
    .bind(org)
    .bind(narrow)
    .execute(&db)
    .await?;
    assert!(cleanup_next(&db, &store).await?);
    assert!(matches!(
        store.get(&narrow_path).await,
        Err(object_store::Error::NotFound { .. })
    ));
    Ok(())
}
