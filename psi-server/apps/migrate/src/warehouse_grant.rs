use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::fs;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    org_id: Uuid,
    member_id: Uuid,
    warehouse_id: Uuid,
    expected_version: i64,
    operator: String,
    reason: String,
    request_id: String,
}

pub async fn run(db: &mut PgConnection, path: &str) -> Result<Value> {
    grant(db, serde_json::from_slice(&fs::read(path)?)?).await
}

async fn grant(db: &mut PgConnection, input: Grant) -> Result<Value> {
    ensure!(
        !input.operator.trim().is_empty()
            && (1..=500).contains(&input.reason.trim().chars().count())
            && (1..=128).contains(&input.request_id.trim().len())
            && input.expected_version > 0,
        "invalid operator, reason, request ID or version"
    );
    let actor = format!("ops:{}", input.operator.trim());
    let mut tx = db.begin().await?;
    sqlx::query("SELECT id FROM organization WHERE id=$1 FOR NO KEY UPDATE")
        .bind(input.org_id)
        .fetch_one(&mut *tx)
        .await?;
    let hash: Vec<u8> = sqlx::query_scalar("SELECT sha256($1)")
        .bind(serde_json::to_vec(&input)?)
        .fetch_one(&mut *tx)
        .await?;
    if let Some((original, reply)) = sqlx::query_as::<_, (Vec<u8>, Value)>(
        "SELECT request_hash,response_body FROM command_result WHERE org_id=$1
        AND actor_ref=$2 AND command_type='warehouse.grant.bootstrap' AND idem_key=$3",
    )
    .bind(input.org_id)
    .bind(&actor)
    .bind(&input.request_id)
    .fetch_optional(&mut *tx)
    .await?
    {
        ensure!(original == hash, "idempotency conflict");
        ensure!(
            reply["code"] != "COMMAND_RECEIPT_EXPIRED",
            "command receipt expired"
        );
        tx.commit().await?;
        return Ok(reply);
    }
    let version: i64 = sqlx::query_scalar(
        "SELECT m.version FROM member m WHERE m.org_id=$1 AND m.id=$2 AND m.enabled AND EXISTS(
            SELECT FROM member_role r WHERE (r.org_id,r.member_id)=(m.org_id,m.id) AND r.role_code='enterprise_admin'
        ) FOR UPDATE",
    )
    .bind(input.org_id)
    .bind(input.member_id)
    .fetch_optional(&mut *tx)
    .await?
    .context("enabled enterprise administrator not found")?;
    ensure!(
        version == input.expected_version,
        "member version conflict (current {version})"
    );
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM warehouse WHERE org_id=$1 AND id=$2 AND enabled
        AND NOT system_managed AND kind IN ('saleable','quarantine') FOR UPDATE",
    )
    .bind(input.org_id)
    .bind(input.warehouse_id)
    .fetch_optional(&mut *tx)
    .await?
    .context("enabled physical or quarantine warehouse not found")?;
    let has_grants: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM warehouse_grant WHERE org_id=$1 AND warehouse_id=$2)",
    )
    .bind(input.org_id)
    .bind(input.warehouse_id)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(!has_grants, "warehouse already has grants");

    sqlx::query("INSERT INTO warehouse_grant(org_id,member_id,warehouse_id) VALUES($1,$2,$3)")
        .bind(input.org_id)
        .bind(input.member_id)
        .bind(input.warehouse_id)
        .execute(&mut *tx)
        .await?;
    let updated: i64 = sqlx::query_scalar(
        "UPDATE member SET version=version+1 WHERE org_id=$1 AND id=$2 RETURNING version",
    )
    .bind(input.org_id)
    .bind(input.member_id)
    .fetch_one(&mut *tx)
    .await?;
    let reply = json!({"org_id": input.org_id, "warehouse_id": input.warehouse_id,
        "member_id": input.member_id, "version": updated, "granted": true});
    sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash,response_status,response_body)
        VALUES($1,$2,'warehouse.grant.bootstrap',$3,$4,$5,200,$6)")
        .bind(input.org_id).bind(&actor).bind(&input.request_id).bind(input.warehouse_id).bind(hash)
        .bind(&reply).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,before_summary,after_summary,reason,request_id,occurred_at)
        VALUES($1,$2,$3,'warehouse.grant.bootstrap','warehouse',$4,$5,$6,$7,$8,clock_timestamp())")
        .bind(input.org_id).bind(Uuid::now_v7()).bind(actor).bind(input.warehouse_id)
        .bind(json!({"member_id": input.member_id, "version": version, "granted": false}))
        .bind(&reply).bind(input.reason.trim()).bind(input.request_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;

    #[sqlx::test(migrations = "../../migrations")]
    async fn bootstraps_only_unassigned_warehouses_for_an_enabled_admin(db: PgPool) {
        let mut conn = db.acquire().await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO organization(id,name,timezone) VALUES ('00000000-0000-0000-0000-000000000001','甲','Asia/Shanghai');
            INSERT INTO member(org_id,id,issuer,subject) VALUES
                ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000002','https://id.test','admin'),
                ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000003','https://id.test','warehouse');
            INSERT INTO member_role(org_id,member_id,role_code) VALUES
                ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000002','enterprise_admin');
            INSERT INTO warehouse(org_id,id,code,name,kind,timezone,system_managed) VALUES
                ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000004','W1','仓库','saleable','Asia/Shanghai',false),
                ('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000005','W2','系统在途仓','transit','Asia/Shanghai',true)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        let input = |member, warehouse, version, key: &str| Grant {
            org_id: Uuid::from_u128(1),
            member_id: Uuid::from_u128(member),
            warehouse_id: Uuid::from_u128(warehouse),
            expected_version: version,
            operator: "test".into(),
            reason: "首次授权".into(),
            request_id: key.into(),
        };
        assert!(grant(&mut conn, input(3, 4, 1, "non-admin")).await.is_err());
        assert!(grant(&mut conn, input(2, 5, 1, "system")).await.is_err());
        let reply = grant(&mut conn, input(2, 4, 1, "first")).await.unwrap();
        assert_eq!(reply["version"], 2);
        assert_eq!(
            grant(&mut conn, input(2, 4, 1, "first")).await.unwrap(),
            reply
        );
        assert!(grant(&mut conn, input(2, 4, 2, "first")).await.is_err());
        assert!(
            grant(&mut conn, input(2, 4, 1, "old-version"))
                .await
                .is_err()
        );
        assert!(
            grant(&mut conn, input(2, 4, 2, "second-grant"))
                .await
                .is_err()
        );
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_event WHERE action='warehouse.grant.bootstrap'",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(audited, 1);
    }
}
