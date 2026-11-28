use anyhow::{Context, Result, bail, ensure};
use psi_grpc::Accounts;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::{collections::BTreeSet, env, fs};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    org_id: Uuid,
    name: String,
    timezone: String,
    subject: Uuid,
    issuer: String,
    operator: String,
    reason: String,
    cost_access: bool,
    warehouses: Vec<Warehouse>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Warehouse {
    code: String,
    name: String,
    timezone: String,
    kind: String,
}

fn env_value(name: &str) -> Result<String> {
    env::var(name).with_context(|| format!("{name} is required"))
}

pub async fn run(db: &mut PgConnection, path: &str) -> Result<Value> {
    let mut cfg: Setup = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        !cfg.org_id.is_nil()
            && !cfg.subject.is_nil()
            && !cfg.name.trim().is_empty()
            && !cfg.operator.trim().is_empty()
            && (1..=500).contains(&cfg.reason.trim().chars().count()),
        "invalid organization, operator, subject or reason"
    );
    cfg.warehouses.sort_by(|a, b| a.code.cmp(&b.code));
    ensure!(
        !cfg.warehouses.windows(2).any(|w| w[0].code == w[1].code),
        "duplicate warehouse code"
    );
    for w in &cfg.warehouses {
        ensure!(
            !w.code.trim().is_empty()
                && !w.name.trim().is_empty()
                && matches!(w.kind.as_str(), "saleable" | "quarantine"),
            "invalid warehouse"
        );
    }
    let digest: Vec<u8> = sqlx::query_scalar("SELECT sha256($1)")
        .bind(serde_json::to_vec(&cfg)?)
        .fetch_one(&mut *db)
        .await?;
    if let Some(reply) = previous(db, cfg.org_id, &digest).await? {
        return Ok(reply);
    }
    let issuer = env_value("ACCOUNT_ISSUER")?;
    ensure!(
        cfg.issuer == issuer,
        "subject issuer does not match configured account service"
    );
    let accounts = Accounts::connect(
        env_value("ACCOUNT_GRPC_URL")?,
        issuer,
        fs::read(env_value("ACCOUNT_CA_FILE")?)?,
        fs::read(env_value("PSI_CERT_FILE")?)?,
        fs::read(env_value("PSI_KEY_FILE")?)?,
    )?;
    let request = Uuid::now_v7().to_string();
    ensure!(
        accounts
            .eligible_member(&cfg.issuer, cfg.subject, cfg.org_id, &request)
            .await
            .map_err(|_| anyhow::anyhow!("account directory unavailable"))?,
        "account is ineligible for member binding"
    );
    let mut tx = db.begin().await?;
    let zones: BTreeSet<_> = std::iter::once(cfg.timezone.as_str())
        .chain(cfg.warehouses.iter().map(|w| w.timezone.as_str()))
        .collect();
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_timezone_names WHERE name=ANY($1)")
            .bind(zones.iter().copied().collect::<Vec<_>>())
            .fetch_one(&mut *tx)
            .await?;
    ensure!(
        found == zones.len() as i64,
        "unrecognized organization or warehouse time zone"
    );
    sqlx::query(
        "INSERT INTO organization(id,name,timezone) VALUES($1,$2,$3) ON CONFLICT(id) DO NOTHING",
    )
    .bind(cfg.org_id)
    .bind(&cfg.name)
    .bind(&cfg.timezone)
    .execute(&mut *tx)
    .await?;
    let (name, zone): (String, String) =
        sqlx::query_as("SELECT name,timezone FROM organization WHERE id=$1 FOR NO KEY UPDATE")
            .bind(cfg.org_id)
            .fetch_one(&mut *tx)
            .await?;
    if let Some(reply) = previous(&mut tx, cfg.org_id, &digest).await? {
        tx.commit().await?;
        return Ok(reply);
    }
    ensure!(
        cfg.name == name && cfg.timezone == zone,
        "existing organization does not match configuration"
    );
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM member_role WHERE org_id=$1 AND role_code='enterprise_admin')",
    )
    .bind(cfg.org_id)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(!existing, "organization already has an administrator");
    let member = Uuid::now_v7();
    sqlx::query("INSERT INTO member(org_id,id,issuer,subject,cost_access) VALUES($1,$2,$3,$4,$5)")
        .bind(cfg.org_id)
        .bind(member)
        .bind(&cfg.issuer)
        .bind(cfg.subject.to_string())
        .bind(cfg.cost_access)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO member_role(org_id,member_id,role_code) VALUES($1,$2,'enterprise_admin')",
    )
    .bind(cfg.org_id)
    .bind(member)
    .execute(&mut *tx)
    .await?;
    let mut grants = Vec::new();
    for w in &cfg.warehouses {
        sqlx::query("INSERT INTO warehouse(org_id,id,code,name,timezone,kind) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(org_id,code) DO NOTHING")
            .bind(cfg.org_id).bind(Uuid::now_v7()).bind(&w.code).bind(&w.name).bind(&w.timezone).bind(&w.kind).execute(&mut *tx).await?;
        let id:Uuid=sqlx::query_scalar("SELECT id FROM warehouse WHERE org_id=$1 AND code=$2 AND name=$3 AND timezone=$4 AND kind=$5 AND enabled AND NOT system_managed FOR SHARE")
            .bind(cfg.org_id).bind(&w.code).bind(&w.name).bind(&w.timezone).bind(&w.kind).fetch_optional(&mut *tx).await?.context("existing warehouse does not match configuration")?;
        sqlx::query("INSERT INTO warehouse_grant(org_id,member_id,warehouse_id) VALUES($1,$2,$3)")
            .bind(cfg.org_id)
            .bind(member)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        grants.push(id);
    }
    let reply = json!({"org_id":cfg.org_id,"member_id":member,"warehouse_ids":grants,"cost_access":cfg.cost_access,"version":1});
    sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash,response_status,response_body)
        VALUES($1,'bootstrap','member.bootstrap','first-admin',$2,$3,201,$4)").bind(cfg.org_id).bind(member).bind(digest).bind(&reply).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,after_summary,reason,request_id,occurred_at)
        VALUES($1,$2,$3,'member.bootstrap','member',$4,$5,$6,$7,clock_timestamp())").bind(cfg.org_id).bind(Uuid::now_v7())
        .bind(&cfg.operator).bind(member).bind(&reply).bind(cfg.reason.trim()).bind(request).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(reply)
}
async fn previous(db: &mut PgConnection, org: Uuid, digest: &[u8]) -> Result<Option<Value>> {
    let stored:Option<(Vec<u8>,Value)>=sqlx::query_as("SELECT request_hash,response_body FROM command_result
        WHERE org_id=$1 AND actor_ref='bootstrap' AND command_type='member.bootstrap' AND idem_key='first-admin'")
        .bind(org).fetch_optional(db).await?;
    match stored {
        Some((original, reply)) if original == digest => {
            ensure!(
                reply["code"] != "COMMAND_RECEIPT_EXPIRED",
                "bootstrap receipt expired"
            );
            Ok(Some(reply))
        }
        Some(_) => bail!("organization already initialized with different inputs"),
        None => Ok(None),
    }
}
