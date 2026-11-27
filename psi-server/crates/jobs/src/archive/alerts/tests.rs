use super::*;
use serde_json::Value;

#[sqlx::test(migrations = "../../migrations")]
async fn archive_keeps_unfinished_channels_online(db: PgPool) -> sqlx::Result<()> {
    sqlx::raw_sql(
        "INSERT INTO organization(id,name) VALUES('00000000-0000-0000-0000-000000000001','测试');
         INSERT INTO alert(org_id,id,kind,severity,subject_type,dedup_key,business_date,status,
                           first_seen_at,last_seen_at,resolved_at)
         SELECT id,md5(n::text)::uuid,'expiry','warning','lot',n::text,current_date-400,
             CASE WHEN n=7 THEN 'open' ELSE 'resolved' END,now()-interval '400 days',
             now()-interval '400 days',CASE WHEN n=7 THEN NULL WHEN n=6 THEN now() ELSE now()-interval '399 days' END
         FROM organization CROSS JOIN generate_series(1,7)n;
         INSERT INTO alert_delivery(org_id,alert_id,channel,target_ref,status,sent_at,attempt_id,lease_until,notice)
         SELECT org_id,id,'webhook','duty',x.state,CASE WHEN x.state='sent' THEN now() END,
            CASE WHEN x.state='sending' THEN gen_random_uuid() END,
            CASE WHEN x.state='sending' THEN now() END,
            CASE WHEN x.state='sending' THEN '{}'::jsonb END
         FROM alert a JOIN (VALUES ('1','sent'),('2','pending'),('3','failed'),('4','review'),('5','sending')) x(key,state)
             ON a.dedup_key=x.key;",
    )
    .execute(&db)
    .await?;
    let before: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('alert',to_jsonb(a),'deliveries',jsonb_build_array(to_jsonb(d)))
         FROM alert a JOIN alert_delivery d ON (d.org_id,d.alert_id)=(a.org_id,a.id) WHERE a.dedup_key='1'",
    ).fetch_one(&db).await?;

    let mut reviewer = db.begin().await?;
    sqlx::query("SELECT FROM alert_delivery WHERE status='sent' FOR UPDATE")
        .execute(&mut *reviewer)
        .await?;
    assert!(!archive_alert_next(&db).await?);
    reviewer.commit().await?;

    // A successful archive insert must roll back if removing the online records fails.
    sqlx::raw_sql("CREATE FUNCTION test_block_archive() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'injected delete failure'; END $$;
        CREATE TRIGGER block_archive BEFORE DELETE ON alert FOR EACH ROW EXECUTE FUNCTION test_block_archive();").execute(&db).await?;
    assert!(archive_alert_next(&db).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM psi_archive.alert")
            .fetch_one(&db)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM alert_delivery")
            .fetch_one(&db)
            .await?,
        5
    );
    sqlx::query("DROP TRIGGER block_archive ON alert")
        .execute(&db)
        .await?;
    let (a, b) = tokio::join!(archive_alert_next(&db), archive_alert_next(&db));
    assert_ne!(a?, b?);
    let (evidence, verified): (Value, bool) = sqlx::query_as(
        "SELECT evidence,evidence_sha256=sha256(convert_to(evidence::text,'UTF8'))
        FROM psi_archive.alert",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(evidence, before);
    assert!(verified);
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT dedup_key FROM alert ORDER BY dedup_key")
            .fetch_all(&db)
            .await?;
    assert_eq!(remaining, ["2", "3", "4", "5", "6", "7"]);
    assert!(
        sqlx::query("DELETE FROM psi_archive.alert")
            .execute(&db)
            .await
            .is_err()
    );
    assert!(!archive_alert_next(&db).await?);
    Ok(())
}
