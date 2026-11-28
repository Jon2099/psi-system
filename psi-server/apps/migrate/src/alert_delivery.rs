use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

pub async fn inspect(db: &mut PgConnection, org: Uuid, alert: Uuid) -> Result<Value> {
    let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('channel',channel,'target_ref',target_ref,
        'delivery_key',CASE WHEN channel<>'in_app' THEN concat_ws('/','psi-alert',org_id,alert_id,channel,target_ref) END,
        'status',status,'attempts',attempts,'last_error',last_error,'uncertain',uncertain,'next_attempt_at',next_attempt_at,
        'lease_until',lease_until,'sent_at',sent_at)) FROM alert_delivery WHERE org_id=$1 AND alert_id=$2 ORDER BY channel,target_ref")
        .bind(org).bind(alert).fetch_all(db).await?;
    Ok(json!({"org_id":org,"alert_id":alert,"deliveries":rows}))
}

pub async fn read_archive(db: &mut PgConnection, org: Uuid, alert: Uuid) -> Result<Value> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('org_id',org_id,'alert_id',alert_id,'archived_at',archived_at,
        'sha256',encode(evidence_sha256,'hex'),'evidence',evidence)
        FROM psi_archive.alert WHERE (org_id,alert_id)=($1,$2)
            AND evidence_sha256=sha256(convert_to(evidence::text,'UTF8'))",
    )
    .bind(org)
    .bind(alert)
    .fetch_optional(db)
    .await?
    .context("verified alert archive not found")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    ConfirmedSent,
    ConfirmedNotSent,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    org_id: Uuid,
    alert_id: Uuid,
    target_ref: String,
    channel: String,
    expected_attempts: i32,
    decision: Decision,
    operator: String,
    evidence_ref: String,
    request_id: String,
}

pub async fn review(db: &mut PgConnection, path: &str) -> Result<Value> {
    let r: Review = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(
        matches!(r.channel.as_str(), "email" | "webhook")
            && r.expected_attempts >= 0
            && (1..=128).contains(&r.operator.trim().len())
            && (1..=128).contains(&r.request_id.trim().len())
            && (1..=500).contains(&r.evidence_ref.trim().len()),
        "invalid delivery review"
    );
    let actor = format!("ops:{}", r.operator);
    let op = "alert.delivery_review";
    let mut tx = db.begin().await?;
    let hash: Vec<u8> = sqlx::query_scalar("SELECT sha256($1)")
        .bind(serde_json::to_vec(&r)?)
        .fetch_one(&mut *tx)
        .await?;
    let claim=sqlx::query("INSERT INTO command_result(org_id,actor_ref,command_type,idem_key,resource_id,request_hash)
        VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(r.org_id).bind(&actor).bind(op).bind(&r.request_id).bind(r.alert_id).bind(&hash)
        .execute(&mut *tx).await?;
    if claim.rows_affected() == 0 {
        let (stored, reply): (Vec<u8>, Value) = sqlx::query_as(
            "SELECT request_hash,response_body FROM command_result
            WHERE (org_id,actor_ref,command_type,idem_key)=($1,$2,$3,$4)",
        )
        .bind(r.org_id)
        .bind(&actor)
        .bind(op)
        .bind(&r.request_id)
        .fetch_one(&mut *tx)
        .await?;
        ensure!(stored == hash, "idempotency conflict");
        ensure!(
            reply["code"] != "COMMAND_RECEIPT_EXPIRED",
            "command receipt expired"
        );
        tx.commit().await?;
        return Ok(reply);
    }
    let target = &r.target_ref;
    let (previous,attempts,expired):(String,i32,bool)=sqlx::query_as("SELECT status,attempts,coalesce(lease_until<=clock_timestamp(),false)
        FROM alert_delivery WHERE (org_id,alert_id,channel,target_ref)=($1,$2,$3,$4) AND notice IS NOT NULL FOR UPDATE")
        .bind(r.org_id).bind(r.alert_id).bind(&r.channel).bind(target).fetch_optional(&mut *tx).await?.context("delivery not found")?;
    ensure!(
        attempts == r.expected_attempts
            && (matches!(previous.as_str(), "review" | "stopped")
                || (previous == "sending" && expired)),
        "delivery is not awaiting review at the supplied attempt count"
    );
    let status = match r.decision {
        Decision::ConfirmedSent => "sent",
        Decision::ConfirmedNotSent => "pending",
    };
    sqlx::query("UPDATE alert_delivery SET status=$5,sent_at=CASE WHEN $5='sent' THEN clock_timestamp() END,
        attempts_at_review=attempts,first_attempt_at=NULL,next_attempt_at=clock_timestamp(),last_error=NULL,
        lease_until=NULL,attempt_id=NULL,uncertain=false WHERE (org_id,alert_id,channel,target_ref)=($1,$2,$3,$4)")
        .bind(r.org_id).bind(r.alert_id).bind(&r.channel).bind(target).bind(status).execute(&mut *tx).await?;
    let after = json!({"alert_id":r.alert_id,"target_ref":target,"channel":r.channel,"status":status,"attempts":attempts,"evidence_ref":r.evidence_ref});
    sqlx::query("INSERT INTO audit_event(org_id,id,actor_ref,action,resource_type,resource_id,before_summary,after_summary,request_id,occurred_at)
        VALUES($1,$2,$3,$4,'alert',$5,$6,$7,$8,now())").bind(r.org_id).bind(Uuid::now_v7()).bind(&actor).bind(op).bind(r.alert_id)
        .bind(json!({"status":previous,"attempts":attempts})).bind(&after).bind(&r.request_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE command_result SET response_status=200,response_body=$5 WHERE (org_id,actor_ref,command_type,idem_key)=($1,$2,$3,$4)")
        .bind(r.org_id).bind(actor).bind(op).bind(r.request_id).bind(&after).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(after)
}
