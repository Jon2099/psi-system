use super::*;
use tonic::Code;

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_changed_envelopes_and_fences_concurrent_replay(db: PgPool) -> sqlx::Result<()> {
    let org = Uuid::now_v7();
    let event = Uuid::now_v7();
    let aggregate = Uuid::now_v7();
    let failed = Utc::now();
    sqlx::query("INSERT INTO organization(id,name) VALUES($1,'test')")
        .bind(org)
        .execute(&db)
        .await?;
    let at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO outbox(org_id,event_id,destination,event_type,aggregate_id,aggregate_version,
            occurred_at,correlation_id,payload,envelope_hash,attempts,first_failed_at,dead_at)
         SELECT $1,$2,'finance','TradePosted.v1',$3,1,$4,'trace','{}',
            psi_event_digest($2,'TradePosted.v1',$1,$3,1,$4,'trace','{}'),20,$4::timestamptz-interval '1 day',$4
         RETURNING dead_at",
    )
    .bind(org)
    .bind(event)
    .bind(aggregate)
    .bind(failed)
    .fetch_one(&db)
    .await?;
    sqlx::query(
        "INSERT INTO outbox_dead_letter(org_id,event_id,destination,event_type,payload,attempts,first_failed_at,last_failed_at,status)
         SELECT org_id,event_id,destination,event_type,payload,attempts,first_failed_at,dead_at,'pending'
         FROM outbox WHERE org_id=$1 AND event_id=$2",
    )
    .bind(org)
    .bind(event)
    .execute(&db)
    .await?;
    let key = DeadLetterKey {
        org_id: org.to_string(),
        event_id: event.to_string(),
        peer: "finance".into(),
        direction: "outbox".into(),
    };
    let request = ReplayDeadLetterRequest {
        key: Some(key.clone()),
        idempotency_key: "repair-a".into(),
        expected_failed_at: at.to_rfc3339(),
        reason: "Fixed the receiver".into(),
    };
    let actor = "spiffe://psi.local/ops/test";
    sqlx::query("UPDATE outbox SET payload='{\"changed\":true}'")
        .execute(&db)
        .await?;
    let mismatch = apply(&db, actor, org, &key, &request).await.unwrap_err();
    assert_eq!(mismatch.message(), "ORIGINAL_ENVELOPE_MISMATCH");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM command_result")
            .fetch_one(&db)
            .await?,
        0
    );
    sqlx::query("UPDATE outbox SET payload='{}'")
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(
        apply(&db, actor, org, &key, &request),
        apply(&db, actor, org, &key, &request),
    );
    let reply = a.unwrap();
    assert_eq!(reply, b.unwrap());
    assert_eq!(reply.status, "queued");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_event WHERE resource_id=$1 AND actor_ref=$2"
        )
        .bind(event)
        .bind(actor)
        .fetch_one(&db)
        .await?,
        1,
    );
    let mut conflict = request.clone();
    conflict.reason = "Changed after commit".into();
    assert_eq!(
        apply(&db, actor, org, &key, &conflict)
            .await
            .unwrap_err()
            .code(),
        Code::AlreadyExists,
    );
    let (attempts, ready, status): (i32, bool, String) = sqlx::query_as(
        "SELECT o.attempts,o.dead_at IS NULL AND o.delivered_at IS NULL AND o.first_failed_at IS NULL,
            d.status FROM outbox o JOIN outbox_dead_letter d USING(org_id,event_id,destination)",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!((attempts, ready, status), (0, true, "replayed".into()));
    Ok(())
}
