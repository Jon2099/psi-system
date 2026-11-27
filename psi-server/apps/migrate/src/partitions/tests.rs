use super::*;

#[sqlx::test(migrations = "../../migrations")]
async fn rejects_changed_archives_before_detach_and_roundtrips_csv(
    mut conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
) -> Result<()> {
    let target = month("2024-02")?;
    let following = target + Months::new(1);
    prepare(&mut conn, Some(target)).await?;
    prepare(&mut conn, Some(following)).await?;
    let future = prepare(&mut conn, None).await?;
    assert_eq!(future.len(), 4);

    sqlx::raw_sql("INSERT INTO organization(id,name) VALUES('00000000-0000-0000-0000-000000000001','测试组织');
        INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,request_id,occurred_at,result,reason)
        SELECT org.id,gen_random_uuid(),'ops:test','reversal.approve','stock_doc',org.id,'test',r.at,r.result,r.reason
        FROM organization org CROSS JOIN (VALUES
            ('2024-02-29 23:59:59.999999Z'::timestamptz,'failed', E'权限不足,请复核\n保留原始记录'),
            ('2024-03-01 00:00:00Z'::timestamptz,'succeeded', NULL)) r(at,result,reason)")
        .execute(&mut *conn).await?;
    let cross_month: Vec<String> = sqlx::query_scalar(
        "SELECT result FROM audit_event WHERE actor_ref='ops:test' ORDER BY occurred_at",
    )
    .fetch_all(&mut *conn)
    .await?;
    assert_eq!(cross_month, ["failed", "succeeded"]);

    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("archive");
    assert!(export(&mut conn, future[0], &path).await.is_err());
    let original = export(&mut conn, target, &path).await?;
    assert_eq!(original.rows, 1);
    let file = path.join(ROWS);
    let bytes = tokio::fs::read(&file).await?;
    tokio::fs::write(&file, b"altered").await?;
    assert!(detach(&mut conn, &path).await.is_err());
    assert!(restore(&mut conn, &path).await.is_err());
    assert_eq!(stats(&mut conn, AUDIT_PARENT).await?.0, 2);
    tokio::fs::write(&file, bytes).await?;

    assert_eq!(detach(&mut conn, &path).await?, original);
    assert_eq!(detach(&mut conn, &path).await?, original);
    assert_eq!(stats(&mut conn, AUDIT_PARENT).await?.0, 1);
    prepare(&mut conn, Some(target)).await?;
    assert!(!attached(&mut conn, "public.audit_event_2024_02", target).await?);
    assert_eq!(restore(&mut conn, &path).await?, original);
    assert_eq!(restore(&mut conn, &path).await?, original);
    let reason: String = sqlx::query_scalar("SELECT reason FROM psi_archive.audit_restore_2024_02")
        .fetch_one(&mut *conn)
        .await?;
    assert_eq!(reason, "权限不足,请复核\n保留原始记录");
    assert!(
        sqlx::query("DELETE FROM psi_archive.audit_event_2024_02")
            .execute(&mut *conn)
            .await
            .is_err()
    );
    Ok(())
}
