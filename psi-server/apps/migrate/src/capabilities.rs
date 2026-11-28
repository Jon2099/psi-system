use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::fs;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    org_id: Uuid,
    member_id: Uuid,
    expected_version: i64,
    operator: String,
    reason: String,
    request_id: String,
    capabilities: Vec<String>,
}

pub async fn run(db: &mut PgConnection, path: &str) -> Result<Value> {
    let mut g: Grant = serde_json::from_slice(&fs::read(path)?)?;
    g.capabilities.sort();
    ensure!(
        !g.capabilities.windows(2).any(|v| v[0] == v[1])
            && g.capabilities.iter().all(|c| matches!(
                c.as_str(),
                "catalog.manage"
                    | "opening.import"
                    | "opening.approve"
                    | "opening.post"
                    | "opening.read"
                    | "recall.contact.read"
                    | "trace.export"
            )),
        "invalid capability list"
    );
    ensure!(
        !g.operator.trim().is_empty()
            && (1..=500).contains(&g.reason.trim().chars().count())
            && (1..=128).contains(&g.request_id.len())
            && g.expected_version > 0,
        "invalid operator, reason, request ID or version"
    );
    let mut tx = db.begin().await?;
    sqlx::query("SELECT id FROM organization WHERE id=$1 FOR NO KEY UPDATE")
        .bind(g.org_id)
        .fetch_one(&mut *tx)
        .await?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM member WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(g.org_id)
            .bind(g.member_id)
            .fetch_optional(&mut *tx)
            .await?
            .context("member not found")?;
    let actor = format!("ops:{}", g.operator);
    let hash: Vec<u8> = sqlx::query_scalar("SELECT sha256($1)")
        .bind(serde_json::to_vec(&g)?)
        .fetch_one(&mut *tx)
        .await?;
    if let Some((original, reply)) = sqlx::query_as::<_, (Vec<u8>, Value)>(
        "SELECT request_hash,response_body FROM command_result WHERE org_id=$1
        AND actor_ref=$2 AND command_type='member.capabilities' AND idem_key=$3",
    )
    .bind(g.org_id)
    .bind(&actor)
    .bind(&g.request_id)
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
    ensure!(
        version == g.expected_version,
        "member version conflict (current {version})"
    );
    let before:Vec<String>=sqlx::query_scalar("SELECT capability FROM member_capability WHERE org_id=$1 AND member_id=$2 ORDER BY capability")
        .bind(g.org_id).bind(g.member_id).fetch_all(&mut *tx).await?;
    let mut after_version = version;
    if before != g.capabilities {
        sqlx::query("DELETE FROM member_capability WHERE org_id=$1 AND member_id=$2 AND NOT(capability=ANY($3))")
            .bind(g.org_id).bind(g.member_id).bind(&g.capabilities).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO member_capability SELECT $1,$2,unnest($3::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(g.org_id)
        .bind(g.member_id)
        .bind(&g.capabilities)
        .execute(&mut *tx)
        .await?;
        after_version = sqlx::query_scalar(
            "UPDATE member SET version=version+1 WHERE org_id=$1 AND id=$2 RETURNING version",
        )
        .bind(g.org_id)
        .bind(g.member_id)
        .fetch_one(&mut *tx)
        .await?;
    }
    let reply =
        json!({"member_id":g.member_id,"capabilities":g.capabilities,"version":after_version});
    sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash,response_status,response_body)
        VALUES($1,$2,'member.capabilities',$3,$4,$5,200,$6)").bind(g.org_id).bind(&actor).bind(&g.request_id).bind(g.member_id)
        .bind(hash).bind(&reply).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,before_summary,after_summary,reason,request_id,occurred_at)
        VALUES($1,$2,$3,'member.capabilities','member',$4,$5,$6,$7,$8,clock_timestamp())")
        .bind(g.org_id).bind(Uuid::now_v7()).bind(actor).bind(g.member_id).bind(json!({"capabilities":before,"version":version})).bind(&reply)
        .bind(g.reason.trim()).bind(g.request_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(reply)
}
