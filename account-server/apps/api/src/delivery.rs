use crate::{
    App, Failure, Reply,
    admin::{Command, reason, version},
    shutdown,
};
use account_storage::Audit;
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, PgConnection, PgPool};
use std::{env, time::Duration};
use uuid::Uuid;

pub struct Delivery {
    client: reqwest::Client,
    endpoint: String,
    credential: String,
    cipher: Aes256Gcm,
    db: PgPool,
}

impl Delivery {
    pub async fn load(db: &PgPool) -> Result<Option<Self>> {
        let Ok(endpoint) = env::var("ACCOUNT_DELIVERY_URL") else {
            return Ok(None);
        };
        anyhow::ensure!(
            crate::client::https_uri(&endpoint),
            "delivery URL must be HTTPS"
        );
        let key = hex::decode(env::var("ACCOUNT_DELIVERY_KEY")?)?;
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow::anyhow!("invalid delivery key"))?;
        let credential = env::var("ACCOUNT_DELIVERY_CREDENTIAL")?;
        anyhow::ensure!(credential.len() >= 24, "delivery credential too short");
        let database = match env::var("ACCOUNT_DELIVERY_DATABASE_URL") {
            Ok(url) => crate::pool(&url, 2).await?,
            Err(_) => db.clone(),
        };
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Some(Self {
            client,
            endpoint,
            credential,
            cipher,
            db: database,
        }))
    }

    pub fn seal(&self, reference: Uuid, ticket: &str) -> Result<Vec<u8>> {
        let mut nonce = [0; 12];
        OsRng.fill_bytes(&mut nonce);
        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: ticket.as_bytes(),
                    aad: reference.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("seal delivery"))?;
        Ok([nonce.as_slice(), ciphertext.as_slice()].concat())
    }

    fn open(&self, reference: Uuid, payload: &[u8]) -> Result<String> {
        let (nonce, cipher) = payload
            .split_at_checked(12)
            .context("invalid delivery payload")?;
        let plain = self
            .cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: cipher,
                    aad: reference.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("open delivery"))?;
        Ok(String::from_utf8(plain)?)
    }
}

#[derive(FromRow)]
struct Job {
    id: Uuid,
    lease_id: Uuid,
    sealed_payload: Vec<u8>,
}

#[derive(FromRow, Serialize)]
struct Recipient {
    account_id: Uuid,
    purpose: String,
    expires_at: chrono::DateTime<chrono::Utc>,
}

pub async fn serve(app: App) -> Result<()> {
    let Some(worker) = &app.delivery else {
        return Ok(());
    };
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => return Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
        if let Err(error) = worker.poll().await {
            crate::internal::db_status(error);
        }
    }
}

impl Delivery {
    async fn poll(&self) -> sqlx::Result<()> {
        sqlx::query("with stale as (
            select d.id from account_ticket_delivery d join activation_ticket t on t.token_digest=d.ticket_digest
            where d.status in ('pending','failed') and (t.expires_at<=clock_timestamp()
                or t.revoked_at is not null or t.consumed_at is not null)
            order by d.id limit 100 for update of d skip locked
        ) update account_ticket_delivery d set status='discarded',sealed_payload=null,lease_id=null,lease_until=null
            from stale where d.id=stale.id")
            .execute(&self.db).await?;
        let job: Option<Job> = sqlx::query_as("with due as (
            select id from account_ticket_delivery where status='pending' and next_attempt_at<=clock_timestamp()
            and (lease_until is null or lease_until<=clock_timestamp())
            order by next_attempt_at,id limit 1 for update skip locked
        ) update account_ticket_delivery d set lease_id=$1,lease_until=clock_timestamp()+interval '30 seconds'
            from due where d.id=due.id returning d.id,d.lease_id,d.sealed_payload")
            .bind(Uuid::now_v7()).fetch_optional(&self.db).await?;
        let Some(job) = job else {
            return Ok(());
        };
        let recipient: Option<Recipient> = sqlx::query_as("select t.account_id,t.purpose,t.expires_at
            from account_ticket_delivery d join activation_ticket t on t.token_digest=d.ticket_digest
            join account a on a.id=t.account_id where d.id=$1 and lease_id=$2 and d.status='pending'
            and t.revoked_at is null and t.consumed_at is null and t.expires_at>clock_timestamp() and a.status='active'")
            .bind(job.id).bind(job.lease_id).fetch_optional(&self.db).await?;
        let Some(recipient) = recipient else {
            return Ok(());
        };
        let result = if let Ok(plain) = self.open(job.id, &job.sealed_payload) {
            match self
                .client
                .post(&self.endpoint)
                .bearer_auth(&self.credential)
                .header("idempotency-key", job.id.to_string())
                .json(
                    &json!({"delivery_ref":job.id,"sub":recipient.account_id,"ticket":plain,
                    "purpose":recipient.purpose,"expires_at":recipient.expires_at}),
                )
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => Ok(()),
                Ok(_) => Err("ADAPTER_STATUS"),
                Err(_) => Err("ADAPTER_UNAVAILABLE"),
            }
        } else {
            Err("INVALID_SEALED_PAYLOAD")
        };

        let mut tx = self.db.begin().await?;
        if let Err(code) = result {
            let state: Option<String> = sqlx::query_scalar("update account_ticket_delivery set
                attempts=least(attempts::bigint+1,2147483647)::integer,attempts_since_retry=attempts_since_retry+1,
                status=case when attempts_since_retry>=4 then 'failed' else 'pending' end,
                next_attempt_at=clock_timestamp()+make_interval(secs=>power(2::numeric,attempts_since_retry)*15),
                last_error=$3,lease_id=null,lease_until=null
                where id=$1 and lease_id=$2 and status='pending' returning status")
                .bind(job.id).bind(job.lease_id).bind(code).fetch_optional(&mut *tx).await?;
            tx.commit().await?;
            if state.as_deref() == Some("failed") {
                tracing::error!(delivery_ref=%job.id,code,"ticket delivery exhausted retries");
            }
        } else {
            // Acquire ticket then delivery in the same order as credential changes.
            let ticket: Option<Vec<u8>> = sqlx::query_scalar("select t.token_digest from activation_ticket t
                join account_ticket_delivery d on d.ticket_digest=t.token_digest where d.id=$1 and d.lease_id=$2
                and t.revoked_at is null and t.consumed_at is null and t.expires_at>clock_timestamp() for update of t")
                .bind(job.id).bind(job.lease_id).fetch_optional(&mut *tx).await?;
            if let Some(ticket) = ticket {
                let updated = sqlx::query("update account_ticket_delivery set status='delivered',sealed_payload=null,
                    attempts=least(attempts::bigint+1,2147483647)::integer,delivered_at=clock_timestamp(),
                    lease_id=null,lease_until=null,last_error=null
                    where id=$1 and lease_id=$2 and status='pending'")
                    .bind(job.id).bind(job.lease_id).execute(&mut *tx).await?;
                if updated.rows_affected() > 0 {
                    sqlx::query("update activation_ticket set delivered_at=clock_timestamp() where token_digest=$1")
                        .bind(ticket).execute(&mut *tx).await?;
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }
}

pub async fn discard_invalid(db: &mut PgConnection, subject: Uuid) -> sqlx::Result<()> {
    sqlx::query("update account_ticket_delivery d set status='discarded',sealed_payload=null,lease_id=null,lease_until=null
        from activation_ticket t where d.ticket_digest=t.token_digest and t.account_id=$1
        and (t.revoked_at is not null or t.consumed_at is not null or t.expires_at<=clock_timestamp())
        and d.status in ('pending','failed')")
        .bind(subject).execute(db).await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub struct Retry {
    expected_version: i64,
    reason: String,
}

pub async fn retry(
    State(app): State<App>,
    headers: HeaderMap,
    Path((sub, reference)): Path<(Uuid, Uuid)>,
    Json(request): Json<Retry>,
) -> Reply {
    let mut command = Command::start(
        &app,
        &headers,
        "account.admin",
        "account.ticket.retry",
        &json!([sub, reference, request]),
    )
    .await?;
    if let Some(response) = command.replay().await? {
        return Ok(response);
    }
    if app.delivery.is_none() {
        return Err(Failure::api(422, "DELIVERY_UNAVAILABLE"));
    }
    let reason = reason(&request.reason)?;
    let row = command.subject(sub).await?;
    version(row.version, request.expected_version)?;
    if row.status != "active" {
        return Err(Failure::api(409, "STATE_CONFLICT"));
    }
    let expires: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("select t.expires_at from activation_ticket t
        join account_ticket_delivery d on d.ticket_digest=t.token_digest where d.id=$1 and t.account_id=$2
        and t.revoked_at is null and t.consumed_at is null and t.expires_at>clock_timestamp() for update of t")
        .bind(reference).bind(sub).fetch_optional(&mut *command.tx).await?;
    let expires = expires.ok_or_else(|| Failure::api(409, "STATE_CONFLICT"))?;
    let result = sqlx::query(
        "update account_ticket_delivery set status='pending',next_attempt_at=clock_timestamp(),
        attempts_since_retry=0,last_error=null where id=$1 and status='failed'",
    )
    .bind(reference)
    .execute(&mut *command.tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(Failure::api(409, "STATE_CONFLICT"));
    }
    let reference_id = reference.to_string();
    let mut audit = Audit::new("ticket_retry", Some(command.actor), Some(sub));
    audit.target = Some(("ticket_delivery", &reference_id));
    audit.reason = Some(reason);
    audit.insert(&mut command.tx).await?;
    command
        .finish(
            Some(sub),
            202,
            json!({"delivery_ref":reference,"sub":sub,"expires_at":expires,"version":row.version}),
        )
        .await
}
